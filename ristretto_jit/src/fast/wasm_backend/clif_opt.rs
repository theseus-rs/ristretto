//! Target-independent CLIF CFG and SSA optimization passes shared by native and `wasm32` backends.

use ahash::{AHashMap, AHashSet};
use cranelift::codegen;
use cranelift::codegen::ir::condcodes::IntCC;
use cranelift::codegen::ir::{
    Block, BlockArg, BlockCall, Inst, InstructionData, Opcode, Type, Value, ValueDef, types,
};

/// Extracts a zero-comparison test (`v == 0` or `v != 0`) from `cond`, returning
/// `Some((v, is_eq_zero))` when `cond` is `icmp eq/ne v, 0`.
fn match_zero_cmp(func: &codegen::ir::Function, cond: Value) -> Option<(Value, bool)> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(cond) else {
        return None;
    };
    let is_const_zero = |v: Value| -> bool {
        let rv = func.dfg.resolve_aliases(v);
        let ValueDef::Result(ci, 0) = func.dfg.value_def(rv) else {
            return false;
        };
        matches!(
            func.dfg.insts[ci],
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } if imm.bits() == 0
        )
    };
    match func.dfg.insts[inst] {
        InstructionData::IntCompare {
            cond: cc @ (IntCC::Equal | IntCC::NotEqual),
            args,
            ..
        } => {
            if is_const_zero(args[1]) {
                Some((func.dfg.resolve_aliases(args[0]), cc == IntCC::Equal))
            } else if is_const_zero(args[0]) {
                Some((func.dfg.resolve_aliases(args[1]), cc == IntCC::Equal))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Dominator-tree walker state for [`prune_redundant_branches`].
struct RedundantBranchPruner<'a> {
    func: &'a codegen::ir::Function,
    dom_children: &'a AHashMap<Block, Vec<Block>>,
    unique_pred: &'a AHashMap<Block, Option<Block>>,
    known_truthy: AHashSet<Value>,
    known_zero: AHashSet<Value>,
    rewrites: Vec<(Inst, BlockCall)>,
}

impl RedundantBranchPruner<'_> {
    fn visit(&mut self, blk: Block) {
        let mut true_edge: Option<(Block, Vec<Value>, Vec<Value>)> = None;
        let mut false_edge: Option<(Block, Vec<Value>, Vec<Value>)> = None;

        if let Some(term) = self.func.layout.last_inst(blk)
            && let InstructionData::Brif { arg, blocks, .. } = self.func.dfg.insts[term]
        {
            let cond = self.func.dfg.resolve_aliases(arg);
            let zero_cmp = match_zero_cmp(self.func, cond);
            let known_taken = if self.known_truthy.contains(&cond) {
                Some(true)
            } else if self.known_zero.contains(&cond) {
                Some(false)
            } else if let Some((v, is_eq_zero)) = zero_cmp {
                if self.known_zero.contains(&v) {
                    Some(is_eq_zero)
                } else if self.known_truthy.contains(&v) {
                    Some(!is_eq_zero)
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(taken) = known_taken {
                self.rewrites
                    .push((term, if taken { blocks[0] } else { blocks[1] }));
            } else {
                let t_blk = blocks[0].block(&self.func.dfg.value_lists);
                let e_blk = blocks[1].block(&self.func.dfg.value_lists);
                if t_blk != e_blk {
                    if self.unique_pred.get(&t_blk).copied().flatten() == Some(blk) {
                        let mut edge_truthy = vec![cond];
                        let mut edge_zero = Vec::new();
                        if let Some((v, is_eq_zero)) = zero_cmp {
                            if is_eq_zero {
                                edge_zero.push(v);
                            } else {
                                edge_truthy.push(v);
                            }
                        }
                        true_edge = Some((t_blk, edge_truthy, edge_zero));
                    }
                    if self.unique_pred.get(&e_blk).copied().flatten() == Some(blk) {
                        let mut edge_truthy = Vec::new();
                        let mut edge_zero = vec![cond];
                        if let Some((v, is_eq_zero)) = zero_cmp {
                            if is_eq_zero {
                                edge_truthy.push(v);
                            } else {
                                edge_zero.push(v);
                            }
                        }
                        false_edge = Some((e_blk, edge_truthy, edge_zero));
                    }
                }
            }
        }

        if let Some(children) = self.dom_children.get(&blk) {
            for &child in children {
                let mut pushed_truthy = Vec::new();
                let mut pushed_zero = Vec::new();
                let edge_facts = if let Some((tb, truthy, zero)) = &true_edge
                    && child == *tb
                {
                    Some((truthy.as_slice(), zero.as_slice()))
                } else if let Some((eb, truthy, zero)) = &false_edge
                    && child == *eb
                {
                    Some((truthy.as_slice(), zero.as_slice()))
                } else {
                    None
                };
                if let Some((truthy, zero)) = edge_facts {
                    for &v in truthy {
                        if self.known_truthy.insert(v) {
                            pushed_truthy.push(v);
                        }
                    }
                    for &v in zero {
                        if self.known_zero.insert(v) {
                            pushed_zero.push(v);
                        }
                    }
                }
                self.visit(child);
                for v in pushed_truthy {
                    self.known_truthy.remove(&v);
                }
                for v in pushed_zero {
                    self.known_zero.remove(&v);
                }
            }
        }
    }
}

/// Dominator-tree redundant `brif` pruning: eliminates dominated null checks, `ifnull` follow-ups,
/// and repeated zero/non-zero tests exposed after Cranelift `egraph` CSE/GVN.
pub(super) fn prune_redundant_branches(ctx: &mut codegen::Context) -> bool {
    let Some(entry) = ctx.func.layout.entry_block() else {
        return false;
    };
    let mut dom_children: AHashMap<Block, Vec<Block>> = AHashMap::default();
    let mut unique_pred: AHashMap<Block, Option<Block>> = AHashMap::default();
    for blk in ctx.func.layout.blocks() {
        if let Some(idom) = ctx.domtree.idom(blk)
            && idom != blk
        {
            dom_children.entry(idom).or_default().push(blk);
        }
        let mut pred_iter = ctx.cfg.pred_iter(blk);
        let single = pred_iter.next().and_then(|first| {
            let b0 = first.block;
            pred_iter.all(|p| p.block == b0).then_some(b0)
        });
        unique_pred.insert(blk, single);
    }

    let mut pruner = RedundantBranchPruner {
        func: &ctx.func,
        dom_children: &dom_children,
        unique_pred: &unique_pred,
        known_truthy: AHashSet::default(),
        known_zero: AHashSet::default(),
        rewrites: Vec::new(),
    };
    pruner.visit(entry);

    if pruner.rewrites.is_empty() {
        return false;
    }
    for (term, destination) in pruner.rewrites {
        ctx.func.dfg.insts[term] = InstructionData::Jump {
            opcode: Opcode::Jump,
            destination,
        };
    }
    true
}

/// Evaluates an integer comparison `lhs <cc> rhs` at width `ty` (`I8`, `I16`, `I32`, or `I64`).
fn eval_int_cc(cc: IntCC, ty: Type, lhs: u64, rhs: u64) -> bool {
    let bits = ty.bits();
    let mask = if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let u_l = lhs & mask;
    let u_r = rhs & mask;
    let sign_extend = |v: u64| -> i64 {
        if bits >= 64 {
            v.cast_signed()
        } else {
            let shift = 64 - bits;
            (v << shift).cast_signed() >> shift
        }
    };
    let s_l = sign_extend(u_l);
    let s_r = sign_extend(u_r);
    match cc {
        IntCC::Equal => u_l == u_r,
        IntCC::NotEqual => u_l != u_r,
        IntCC::SignedLessThan => s_l < s_r,
        IntCC::SignedGreaterThanOrEqual => s_l >= s_r,
        IntCC::SignedGreaterThan => s_l > s_r,
        IntCC::SignedLessThanOrEqual => s_l <= s_r,
        IntCC::UnsignedLessThan => u_l < u_r,
        IntCC::UnsignedGreaterThanOrEqual => u_l >= u_r,
        IntCC::UnsignedGreaterThan => u_l > u_r,
        IntCC::UnsignedLessThanOrEqual => u_l <= u_r,
    }
}

/// Returns the constant 64-bit value of `v` if `v` is defined by an `iconst` instruction.
fn value_const_u64(func: &codegen::ir::Function, v: Value) -> Option<u64> {
    let rv = func.dfg.resolve_aliases(v);
    let ValueDef::Result(inst, 0) = func.dfg.value_def(rv) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits().cast_unsigned()),
        _ => None,
    }
}

/// Evaluates a pure side-effect-free CLIF instruction given an environment of known constant values.
fn eval_pure_inst(
    func: &codegen::ir::Function,
    inst: Inst,
    env: &AHashMap<Value, u64>,
) -> Option<u64> {
    let lookup = |v: Value| -> Option<u64> {
        let rv = func.dfg.resolve_aliases(v);
        env.get(&rv).copied().or_else(|| value_const_u64(func, rv))
    };
    let res_ty = func
        .dfg
        .inst_results(inst)
        .first()
        .map(|&r| func.dfg.value_type(r))?;
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits().cast_unsigned()),
        InstructionData::Unary { opcode, arg } => {
            let v = lookup(arg)?;
            let src_ty = func.dfg.value_type(arg);
            let dst_bits = res_ty.bits();
            let dst_mask = if dst_bits >= 64 {
                u64::MAX
            } else {
                (1u64 << dst_bits) - 1
            };
            match opcode {
                Opcode::Ireduce => Some(v & dst_mask),
                Opcode::Uextend => {
                    let src_bits = src_ty.bits();
                    let src_mask = if src_bits >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << src_bits) - 1
                    };
                    Some((v & src_mask) & dst_mask)
                }
                Opcode::Sextend => {
                    let src_bits = src_ty.bits();
                    let shift = 64u32.saturating_sub(src_bits);
                    let se = ((v << shift).cast_signed() >> shift).cast_unsigned();
                    Some(se & dst_mask)
                }
                _ => None,
            }
        }
        InstructionData::Binary { opcode, args } => {
            let a = lookup(args[0])?;
            let b = lookup(args[1])?;
            let bits = res_ty.bits();
            let mask = if bits >= 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            match opcode {
                Opcode::Iadd => Some(a.wrapping_add(b) & mask),
                Opcode::Isub => Some(a.wrapping_sub(b) & mask),
                Opcode::Band => Some((a & b) & mask),
                Opcode::Bor => Some((a | b) & mask),
                Opcode::Bxor => Some((a ^ b) & mask),
                _ => None,
            }
        }
        InstructionData::IntCompare { cond, args, .. } => {
            let a = lookup(args[0])?;
            let b = lookup(args[1])?;
            let cmp_ty = func.dfg.value_type(args[0]);
            Some(u64::from(eval_int_cc(cond, cmp_ty, a, b)))
        }
        _ => None,
    }
}

/// Returns `true` if `inst` is a pure side-effect-free integer op safe to skip during jump threading.
fn is_pure_threadable_inst(data: &InstructionData) -> bool {
    matches!(
        *data,
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            ..
        } | InstructionData::Unary {
            opcode: Opcode::Ireduce | Opcode::Uextend | Opcode::Sextend,
            ..
        } | InstructionData::Binary {
            opcode: Opcode::Iadd | Opcode::Isub | Opcode::Band | Opcode::Bor | Opcode::Bxor,
            ..
        } | InstructionData::IntCompare { .. }
    )
}

/// Rewrites every occurrence of `old_val` to `new_val` in a [`BlockCall`]'s argument list.
fn rewrite_block_call(
    dfg: &mut codegen::ir::DataFlowGraph,
    bc: BlockCall,
    old_val: Value,
    new_val: Value,
) -> (BlockCall, bool) {
    let target = bc.block(&dfg.value_lists);
    let mut changed = false;
    let args: Vec<BlockArg> = bc
        .args(&dfg.value_lists)
        .map(|a| match a {
            BlockArg::Value(v) if v == old_val => {
                changed = true;
                BlockArg::Value(new_val)
            }
            other => other,
        })
        .collect();
    if changed {
        (dfg.block_call(target, &args), true)
    } else {
        (bc, false)
    }
}

/// Replaces all uses of `old_val` with `new_val` inside every block `u != skip_block` that is
/// dominated by `dom_root`.
fn replace_uses_in_dom_subtree(
    ctx: &mut codegen::Context,
    dom_root: Block,
    skip_block: Block,
    old_val: Value,
    new_val: Value,
) {
    let blocks: Vec<Block> = ctx
        .func
        .layout
        .blocks()
        .filter(|&b| b != skip_block && ctx.domtree.dominates(dom_root, b, &ctx.func.layout))
        .collect();
    for blk in blocks {
        let mut cursor = ctx.func.layout.first_inst(blk);
        while let Some(inst) = cursor {
            cursor = ctx.func.layout.next_inst(inst);
            for arg in ctx.func.dfg.inst_args_mut(inst) {
                if *arg == old_val {
                    *arg = new_val;
                }
            }
            match ctx.func.dfg.insts[inst] {
                InstructionData::Jump { destination, .. } => {
                    let (new_bc, changed) =
                        rewrite_block_call(&mut ctx.func.dfg, destination, old_val, new_val);
                    if changed {
                        ctx.func.dfg.insts[inst] = InstructionData::Jump {
                            opcode: Opcode::Jump,
                            destination: new_bc,
                        };
                    }
                }
                InstructionData::Brif {
                    opcode,
                    arg,
                    blocks: [b0, b1],
                } => {
                    let (nb0, c0) = rewrite_block_call(&mut ctx.func.dfg, b0, old_val, new_val);
                    let (nb1, c1) = rewrite_block_call(&mut ctx.func.dfg, b1, old_val, new_val);
                    if c0 || c1 {
                        ctx.func.dfg.insts[inst] = InstructionData::Brif {
                            opcode,
                            arg,
                            blocks: [nb0, nb1],
                        };
                    }
                }
                InstructionData::BranchTable { table, .. } => {
                    if let Some(branches) = ctx
                        .func
                        .stencil
                        .dfg
                        .jump_tables
                        .get(table)
                        .map(|jt| jt.all_branches().to_vec())
                    {
                        let mut any_changed = false;
                        let mut updated = Vec::with_capacity(branches.len());
                        for bc in branches {
                            let (nb, changed) =
                                rewrite_block_call(&mut ctx.func.dfg, bc, old_val, new_val);
                            any_changed |= changed;
                            updated.push(nb);
                        }
                        if any_changed
                            && let Some(jt) = ctx.func.stencil.dfg.jump_tables.get_mut(table)
                        {
                            for (slot, nb) in jt.all_branches_mut().iter_mut().zip(updated) {
                                *slot = nb;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Compact deduplicated set of blocks using a single SSA value, constructed while scanning
/// blocks strictly once in layout order (zero heap allocation for values used in `<= 2` blocks).
enum BlockUses {
    One(Block),
    Two(Block, Block),
    Many(Vec<Block>),
}

impl BlockUses {
    #[inline]
    fn record(&mut self, blk: Block) {
        match self {
            Self::One(b0) => {
                if *b0 != blk {
                    *self = Self::Two(*b0, blk);
                }
            }
            Self::Two(b0, b1) => {
                if *b0 != blk && *b1 != blk {
                    *self = Self::Many(vec![*b0, *b1, blk]);
                }
            }
            Self::Many(list) => {
                if list.last() != Some(&blk) {
                    list.push(blk);
                }
            }
        }
    }

    #[inline]
    fn all_blocks(&self, mut f: impl FnMut(Block) -> bool) -> bool {
        match self {
            Self::One(b0) => f(*b0),
            Self::Two(b0, b1) => f(*b0) && f(*b1),
            Self::Many(list) => list.iter().copied().all(f),
        }
    }

    #[inline]
    fn used_outside(&self, blk: Block) -> bool {
        !self.all_blocks(|u| u == blk)
    }
}

fn collect_value_use_blocks(ctx: &codegen::Context) -> AHashMap<Value, BlockUses> {
    let mut use_blocks: AHashMap<Value, BlockUses> = AHashMap::with_hasher(CLIF_OPT_HASH_STATE);
    for blk in ctx.func.layout.blocks() {
        let mut record_use = |v: Value| {
            use_blocks
                .entry(v)
                .and_modify(|u| u.record(blk))
                .or_insert(BlockUses::One(blk));
        };
        for inst in ctx.func.layout.block_insts(blk) {
            for &v in ctx.func.dfg.inst_args(inst) {
                record_use(ctx.func.dfg.resolve_aliases(v));
            }
            for bc in ctx.func.dfg.insts[inst]
                .branch_destination(&ctx.func.dfg.jump_tables, &ctx.func.dfg.exception_tables)
            {
                for a in bc.args(&ctx.func.dfg.value_lists) {
                    if let BlockArg::Value(v) = a {
                        record_use(ctx.func.dfg.resolve_aliases(v));
                    }
                }
            }
        }
    }
    use_blocks
}

/// Candidate predecessor edge to redirect during [`thread_constant_branches`].
struct ThreadedEdge {
    pred_blk: Block,
    pred_inst: Inst,
    /// `None` = `Jump`, `Some(0)` = `Brif` then-branch, `Some(1)` = `Brif` else-branch.
    brif_slot: Option<usize>,
    taken: bool,
    param_map: AHashMap<Value, Value>,
    const_env: AHashMap<Value, u64>,
}

/// Deterministic `ahash::RandomState` for internal compiler IR maps (eliminates repeated OS
/// entropy seeding on hot JIT optimization passes).
const CLIF_OPT_HASH_STATE: ahash::RandomState = ahash::RandomState::with_seeds(
    0x517c_c1b7_2722_0a95,
    0x9e37_79b9_7f4a_7c15,
    0x243f_6a88_85a3_08d3,
    0x1319_8a2e_0370_7344,
);

/// General-purpose constant-parameter jump threading: redirects predecessors passing compile-time
/// constants (e.g. folded `static final` enum or boolean return values from inlined callees)
/// straight past pure merge-and-branch blocks to the statically taken successor.
#[expect(
    clippy::too_many_lines,
    reason = "single-pass CFG/SSA jump-threading analysis and dominance-preserving edge rewrite"
)]
pub(super) fn thread_constant_branches(ctx: &mut codegen::Context) -> bool {
    let has_candidate = ctx.func.layout.blocks().any(|blk| {
        !ctx.func.dfg.block_params(blk).is_empty()
            && ctx
                .func
                .layout
                .last_inst(blk)
                .is_some_and(|t| matches!(ctx.func.dfg.insts[t], InstructionData::Brif { .. }))
    });
    if !has_candidate {
        return false;
    }

    let mut unique_pred: AHashMap<Block, Option<Block>> =
        AHashMap::with_hasher(CLIF_OPT_HASH_STATE);
    let mut use_blocks: AHashMap<Value, BlockUses> = AHashMap::with_hasher(CLIF_OPT_HASH_STATE);

    for blk in ctx.func.layout.blocks() {
        let mut pred_iter = ctx.cfg.pred_iter(blk);
        let single = pred_iter.next().and_then(|first| {
            let b0 = first.block;
            pred_iter.all(|p| p.block == b0).then_some(b0)
        });
        unique_pred.insert(blk, single);

        let mut record_use = |v: Value| {
            use_blocks
                .entry(v)
                .and_modify(|u| u.record(blk))
                .or_insert(BlockUses::One(blk));
        };
        for inst in ctx.func.layout.block_insts(blk) {
            for &v in ctx.func.dfg.inst_args(inst) {
                record_use(ctx.func.dfg.resolve_aliases(v));
            }
            for bc in ctx.func.dfg.insts[inst]
                .branch_destination(&ctx.func.dfg.jump_tables, &ctx.func.dfg.exception_tables)
            {
                for a in bc.args(&ctx.func.dfg.value_lists) {
                    if let BlockArg::Value(v) = a {
                        record_use(ctx.func.dfg.resolve_aliases(v));
                    }
                }
            }
        }
    }

    let blocks_snapshot: Vec<Block> = ctx.func.layout.blocks().collect();
    let mut touched: AHashSet<Block> = AHashSet::with_hasher(CLIF_OPT_HASH_STATE);
    let mut any_changed = false;

    for blk in blocks_snapshot {
        if touched.contains(&blk) {
            continue;
        }
        let params_b: Vec<Value> = ctx.func.dfg.block_params(blk).to_vec();
        if params_b.is_empty() {
            continue;
        }
        let Some(term) = ctx.func.layout.last_inst(blk) else {
            continue;
        };
        let InstructionData::Brif {
            arg: cond_val,
            blocks: [call_t, call_f],
            ..
        } = ctx.func.dfg.insts[term]
        else {
            continue;
        };
        let t_blk = call_t.block(&ctx.func.dfg.value_lists);
        let f_blk = call_f.block(&ctx.func.dfg.value_lists);
        if t_blk == blk
            || f_blk == blk
            || t_blk == f_blk
            || touched.contains(&t_blk)
            || touched.contains(&f_blk)
        {
            continue;
        }

        // Verify every non-terminator instruction in `blk` is pure and bounded.
        let mut body_insts: Vec<Inst> = Vec::new();
        let mut pure_ok = true;
        for inst in ctx.func.layout.block_insts(blk) {
            if inst == term {
                break;
            }
            if !is_pure_threadable_inst(&ctx.func.dfg.insts[inst]) || body_insts.len() >= 16 {
                pure_ok = false;
                break;
            }
            body_insts.push(inst);
        }
        if !pure_ok {
            continue;
        }

        let mut local_defs: Vec<Value> = params_b.clone();
        for &inst in &body_insts {
            for &r in ctx.func.dfg.inst_results(inst) {
                local_defs.push(r);
            }
        }
        let mut local_def_set: AHashSet<Value> =
            AHashSet::with_capacity_and_hasher(local_defs.len(), CLIF_OPT_HASH_STATE);
        local_def_set.extend(local_defs.iter().copied());

        // Classify any `local_defs` used outside `blk`: every external use must lie strictly
        // inside an exclusively-owned successor (`unique_pred == Some(blk)`).
        let t_exclusive = unique_pred.get(&t_blk).copied().flatten() == Some(blk);
        let f_exclusive = unique_pred.get(&f_blk).copied().flatten() == Some(blk);
        let mut escapes_to_t: Vec<Value> = Vec::new();
        let mut escapes_to_f: Vec<Value> = Vec::new();
        let mut escapes_valid = true;
        for &v in &local_defs {
            let Some(ublks) = use_blocks.get(&v) else {
                continue;
            };
            let mut used_t = false;
            let mut used_f = false;
            let ok = ublks.all_blocks(|u| {
                if u == blk {
                    return true;
                }
                if t_exclusive && ctx.domtree.dominates(t_blk, u, &ctx.func.layout) {
                    used_t = true;
                    true
                } else if f_exclusive && ctx.domtree.dominates(f_blk, u, &ctx.func.layout) {
                    used_f = true;
                    true
                } else {
                    false
                }
            });
            if !ok {
                escapes_valid = false;
                break;
            }
            if used_t {
                escapes_to_t.push(v);
            }
            if used_f {
                escapes_to_f.push(v);
            }
        }
        if !escapes_valid {
            continue;
        }

        // Evaluate every incoming `Jump` or `Brif` predecessor edge to `blk`.
        let call_t_args: Vec<BlockArg> = call_t.args(&ctx.func.dfg.value_lists).collect();
        let call_f_args: Vec<BlockArg> = call_f.args(&ctx.func.dfg.value_lists).collect();

        let preds: Vec<(Block, Inst)> = ctx.cfg.pred_iter(blk).map(|p| (p.block, p.inst)).collect();
        let mut threaded: Vec<ThreadedEdge> = Vec::new();

        for (pred_blk, pred_inst) in preds {
            if pred_blk == blk
                || touched.contains(&pred_blk)
                || ctx.domtree.dominates(blk, pred_blk, &ctx.func.layout)
            {
                continue;
            }
            let edges: Vec<(Option<usize>, BlockCall)> = match ctx.func.dfg.insts[pred_inst] {
                InstructionData::Jump { destination, .. }
                    if destination.block(&ctx.func.dfg.value_lists) == blk =>
                {
                    vec![(None, destination)]
                }
                InstructionData::Brif {
                    blocks: [b0, b1], ..
                } => {
                    let mut v = Vec::new();
                    if b0.block(&ctx.func.dfg.value_lists) == blk {
                        v.push((Some(0), b0));
                    }
                    if b1.block(&ctx.func.dfg.value_lists) == blk {
                        v.push((Some(1), b1));
                    }
                    v
                }
                _ => continue,
            };

            for (brif_slot, pred_bc) in edges {
                let raw_args: Vec<BlockArg> = pred_bc.args(&ctx.func.dfg.value_lists).collect();
                if raw_args.len() != params_b.len() {
                    continue;
                }
                let mut param_map: AHashMap<Value, Value> =
                    AHashMap::with_capacity_and_hasher(params_b.len(), CLIF_OPT_HASH_STATE);
                let mut const_env: AHashMap<Value, u64> =
                    AHashMap::with_hasher(CLIF_OPT_HASH_STATE);
                let mut all_values = true;
                for (&p, &a) in params_b.iter().zip(raw_args.iter()) {
                    if let BlockArg::Value(v) = a {
                        let rv = ctx.func.dfg.resolve_aliases(v);
                        param_map.insert(p, rv);
                        if let Some(c) = value_const_u64(&ctx.func, rv) {
                            const_env.insert(p, c);
                        }
                    } else {
                        all_values = false;
                        break;
                    }
                }
                if !all_values {
                    continue;
                }
                for &inst in &body_insts {
                    if let Some(val) = eval_pure_inst(&ctx.func, inst, &const_env)
                        && let Some(&res) = ctx.func.dfg.inst_results(inst).first()
                    {
                        const_env.insert(res, val);
                    }
                }
                let cond_resolved = ctx.func.dfg.resolve_aliases(cond_val);
                let Some(&cond_bits) = const_env.get(&cond_resolved) else {
                    continue;
                };
                let taken = cond_bits != 0;
                let dest_escapes = if taken { &escapes_to_t } else { &escapes_to_f };
                let dest_args = if taken { &call_t_args } else { &call_f_args };
                let can_materialize =
                    |v: Value| -> bool { param_map.contains_key(&v) || const_env.contains_key(&v) };
                if !dest_escapes.iter().all(|&v| can_materialize(v)) {
                    continue;
                }
                if !dest_args.iter().all(|a| match *a {
                    BlockArg::Value(v) => {
                        let rv = ctx.func.dfg.resolve_aliases(v);
                        !local_def_set.contains(&rv) || can_materialize(rv)
                    }
                    _ => true,
                }) {
                    continue;
                }
                threaded.push(ThreadedEdge {
                    pred_blk,
                    pred_inst,
                    brif_slot,
                    taken,
                    param_map,
                    const_env,
                });
            }
        }

        if threaded.is_empty() {
            continue;
        }

        let threads_to_t = threaded.iter().any(|e| e.taken);
        let threads_to_f = threaded.iter().any(|e| !e.taken);

        // Promote any `blk`-defined values used in `dom(t_blk)` / `dom(f_blk)` into block params
        // of the respective successor before redirecting predecessor edges around `blk`.
        let mut new_call_t_args = call_t_args.clone();
        let mut new_call_f_args = call_f_args.clone();
        let mut blk_term_changed = false;
        if threads_to_t && !escapes_to_t.is_empty() {
            for &v in &escapes_to_t {
                let ty = ctx.func.dfg.value_type(v);
                let new_param = ctx.func.dfg.append_block_param(t_blk, ty);
                replace_uses_in_dom_subtree(ctx, t_blk, blk, v, new_param);
                new_call_t_args.push(BlockArg::Value(v));
                blk_term_changed = true;
            }
        }
        if threads_to_f && !escapes_to_f.is_empty() {
            for &v in &escapes_to_f {
                let ty = ctx.func.dfg.value_type(v);
                let new_param = ctx.func.dfg.append_block_param(f_blk, ty);
                replace_uses_in_dom_subtree(ctx, f_blk, blk, v, new_param);
                new_call_f_args.push(BlockArg::Value(v));
                blk_term_changed = true;
            }
        }
        if blk_term_changed {
            let nb0 = ctx.func.dfg.block_call(t_blk, &new_call_t_args);
            let nb1 = ctx.func.dfg.block_call(f_blk, &new_call_f_args);
            ctx.func.dfg.insts[term] = InstructionData::Brif {
                opcode: Opcode::Brif,
                arg: cond_val,
                blocks: [nb0, nb1],
            };
        }

        // Rewrite every threadable predecessor edge to jump directly to `t_blk` or `f_blk`.
        for edge in threaded {
            let dest_blk = if edge.taken { t_blk } else { f_blk };
            let orig_dest_args = if edge.taken {
                &call_t_args
            } else {
                &call_f_args
            };
            let extra_vals = if edge.taken {
                &escapes_to_t
            } else {
                &escapes_to_f
            };
            let mut resolve_arg = |v: Value| -> Value {
                let rv = ctx.func.dfg.resolve_aliases(v);
                if let Some(&mapped) = edge.param_map.get(&rv) {
                    mapped
                } else if local_def_set.contains(&rv)
                    && let Some(&c) = edge.const_env.get(&rv)
                {
                    let ty = ctx.func.dfg.value_type(rv);
                    let inst = ctx.func.dfg.make_inst(InstructionData::UnaryImm {
                        opcode: Opcode::Iconst,
                        imm: c.cast_signed().into(),
                    });
                    ctx.func.layout.insert_inst(inst, edge.pred_inst);
                    ctx.func.dfg.make_inst_results(inst, ty);
                    ctx.func
                        .dfg
                        .inst_results(inst)
                        .first()
                        .copied()
                        .unwrap_or(rv)
                } else {
                    rv
                }
            };
            let mut target_args: Vec<BlockArg> =
                Vec::with_capacity(orig_dest_args.len() + extra_vals.len());
            for &a in orig_dest_args {
                match a {
                    BlockArg::Value(v) => target_args.push(BlockArg::Value(resolve_arg(v))),
                    other => target_args.push(other),
                }
            }
            for &v in extra_vals {
                target_args.push(BlockArg::Value(resolve_arg(v)));
            }
            let new_bc = ctx.func.dfg.block_call(dest_blk, &target_args);
            match edge.brif_slot {
                None => {
                    ctx.func.dfg.insts[edge.pred_inst] = InstructionData::Jump {
                        opcode: Opcode::Jump,
                        destination: new_bc,
                    };
                }
                Some(slot) => {
                    if let InstructionData::Brif {
                        opcode,
                        arg,
                        mut blocks,
                    } = ctx.func.dfg.insts[edge.pred_inst]
                    {
                        if let Some(entry) = blocks.get_mut(slot) {
                            *entry = new_bc;
                        }
                        ctx.func.dfg.insts[edge.pred_inst] = InstructionData::Brif {
                            opcode,
                            arg,
                            blocks,
                        };
                    }
                }
            }
            touched.insert(edge.pred_blk);
        }

        touched.insert(blk);
        touched.insert(t_blk);
        touched.insert(f_blk);
        any_changed = true;
    }

    any_changed
}

/// Forwards constant-passing predecessor edges directly past pure single-jump merge blocks (such
/// as inlined `boolean`/`enum` `ireturn` blocks that normalize `val & 1` / `sextend` and `jump`
/// into a caller's merge-and-branch block), exposing constant arguments directly to
/// [`thread_constant_branches`].
#[expect(
    clippy::too_many_lines,
    reason = "single-pass constant-forwarding CFG rewrite mirroring thread_constant_branches"
)]
pub(super) fn forward_constant_jumps(ctx: &mut codegen::Context) -> bool {
    let has_candidate = ctx.func.layout.blocks().any(|blk| {
        !ctx.func.dfg.block_params(blk).is_empty()
            && ctx
                .func
                .layout
                .last_inst(blk)
                .is_some_and(|t| matches!(ctx.func.dfg.insts[t], InstructionData::Jump { .. }))
    });
    if !has_candidate {
        return false;
    }

    let use_blocks = collect_value_use_blocks(ctx);
    let blocks_snapshot: Vec<Block> = ctx.func.layout.blocks().collect();
    let mut touched: AHashSet<Block> = AHashSet::with_hasher(CLIF_OPT_HASH_STATE);
    let mut any_changed = false;

    for blk in blocks_snapshot {
        if touched.contains(&blk) {
            continue;
        }
        let params_b: Vec<Value> = ctx.func.dfg.block_params(blk).to_vec();
        if params_b.is_empty() {
            continue;
        }
        let Some(term) = ctx.func.layout.last_inst(blk) else {
            continue;
        };
        let InstructionData::Jump { destination, .. } = ctx.func.dfg.insts[term] else {
            continue;
        };
        let dest_blk = destination.block(&ctx.func.dfg.value_lists);
        if dest_blk == blk || touched.contains(&dest_blk) {
            continue;
        }
        let mut body_insts: Vec<Inst> = Vec::new();
        let mut pure_ok = true;
        for inst in ctx.func.layout.block_insts(blk) {
            if inst == term {
                break;
            }
            if !is_pure_threadable_inst(&ctx.func.dfg.insts[inst]) || body_insts.len() >= 8 {
                pure_ok = false;
                break;
            }
            body_insts.push(inst);
        }
        if !pure_ok {
            continue;
        }
        let mut local_defs: Vec<Value> = params_b.clone();
        for &inst in &body_insts {
            for &r in ctx.func.dfg.inst_results(inst) {
                local_defs.push(r);
            }
        }
        // Only forward past `blk` when none of its defs are directly referenced outside `blk`.
        if local_defs
            .iter()
            .any(|v| use_blocks.get(v).is_some_and(|ubs| ubs.used_outside(blk)))
        {
            continue;
        }
        let mut local_def_set: AHashSet<Value> =
            AHashSet::with_capacity_and_hasher(local_defs.len(), CLIF_OPT_HASH_STATE);
        local_def_set.extend(local_defs.iter().copied());
        let dest_args: Vec<BlockArg> = destination.args(&ctx.func.dfg.value_lists).collect();

        let preds: Vec<(Block, Inst)> = ctx.cfg.pred_iter(blk).map(|p| (p.block, p.inst)).collect();
        let mut forwarded = Vec::new();
        for (pred_blk, pred_inst) in preds {
            if pred_blk == blk || pred_blk == dest_blk || touched.contains(&pred_blk) {
                continue;
            }
            let edges: Vec<(Option<usize>, BlockCall)> = match ctx.func.dfg.insts[pred_inst] {
                InstructionData::Jump { destination: d, .. }
                    if d.block(&ctx.func.dfg.value_lists) == blk =>
                {
                    vec![(None, d)]
                }
                InstructionData::Brif {
                    blocks: [b0, b1], ..
                } => {
                    let mut v = Vec::new();
                    if b0.block(&ctx.func.dfg.value_lists) == blk {
                        v.push((Some(0), b0));
                    }
                    if b1.block(&ctx.func.dfg.value_lists) == blk {
                        v.push((Some(1), b1));
                    }
                    v
                }
                _ => continue,
            };
            for (brif_slot, pred_bc) in edges {
                let mut param_map: AHashMap<Value, Value> =
                    AHashMap::with_capacity_and_hasher(params_b.len(), CLIF_OPT_HASH_STATE);
                let mut const_env: AHashMap<Value, u64> =
                    AHashMap::with_hasher(CLIF_OPT_HASH_STATE);
                let mut any_const = false;
                for (&param, arg) in params_b.iter().zip(pred_bc.args(&ctx.func.dfg.value_lists)) {
                    if let BlockArg::Value(v) = arg {
                        let rv = ctx.func.dfg.resolve_aliases(v);
                        param_map.insert(param, rv);
                        if let Some(c) = value_const_u64(&ctx.func, rv) {
                            const_env.insert(param, c);
                            any_const = true;
                        }
                    }
                }
                if !any_const {
                    continue;
                }
                for &inst in &body_insts {
                    if let Some(val) = eval_pure_inst(&ctx.func, inst, &const_env)
                        && let Some(&res) = ctx.func.dfg.inst_results(inst).first()
                    {
                        const_env.insert(res, val);
                    }
                }
                let can_materialize =
                    |v: Value| -> bool { param_map.contains_key(&v) || const_env.contains_key(&v) };
                if !dest_args.iter().all(|a| match *a {
                    BlockArg::Value(v) => {
                        let rv = ctx.func.dfg.resolve_aliases(v);
                        !local_def_set.contains(&rv) || can_materialize(rv)
                    }
                    _ => true,
                }) {
                    continue;
                }
                forwarded.push((pred_blk, pred_inst, brif_slot, param_map, const_env));
            }
        }
        if forwarded.is_empty() {
            continue;
        }
        for (pred_blk, pred_inst, brif_slot, param_map, const_env) in forwarded {
            let mut new_args: Vec<BlockArg> = Vec::with_capacity(dest_args.len());
            for &a in &dest_args {
                match a {
                    BlockArg::Value(v) => {
                        let rv = ctx.func.dfg.resolve_aliases(v);
                        let resolved = if let Some(&mapped) = param_map.get(&rv) {
                            mapped
                        } else if local_def_set.contains(&rv)
                            && let Some(&c) = const_env.get(&rv)
                        {
                            let ty = ctx.func.dfg.value_type(rv);
                            let inst = ctx.func.dfg.make_inst(InstructionData::UnaryImm {
                                opcode: Opcode::Iconst,
                                imm: c.cast_signed().into(),
                            });
                            ctx.func.layout.insert_inst(inst, pred_inst);
                            ctx.func.dfg.make_inst_results(inst, ty);
                            ctx.func
                                .dfg
                                .inst_results(inst)
                                .first()
                                .copied()
                                .unwrap_or(rv)
                        } else {
                            rv
                        };
                        new_args.push(BlockArg::Value(resolved));
                    }
                    other => new_args.push(other),
                }
            }
            let new_bc = ctx.func.dfg.block_call(dest_blk, &new_args);
            match brif_slot {
                None => {
                    ctx.func.dfg.insts[pred_inst] = InstructionData::Jump {
                        opcode: Opcode::Jump,
                        destination: new_bc,
                    };
                }
                Some(slot) => {
                    if let InstructionData::Brif {
                        opcode,
                        arg,
                        mut blocks,
                    } = ctx.func.dfg.insts[pred_inst]
                    {
                        if let Some(entry) = blocks.get_mut(slot) {
                            *entry = new_bc;
                        }
                        ctx.func.dfg.insts[pred_inst] = InstructionData::Brif {
                            opcode,
                            arg,
                            blocks,
                        };
                    }
                }
            }
            touched.insert(pred_blk);
        }
        touched.insert(blk);
        touched.insert(dest_blk);
        any_changed = true;
    }
    any_changed
}

enum DiamondArg {
    Shared(Value),
    Consts(Type, u64, u64),
}

/// Collapses pure constant-producing boolean diamonds (`brif cond, (jump M(c_t)), (jump M(c_f))`
/// produced by Java `if_icmpcc L; iconst_1; goto E; L: iconst_0; E:` patterns) into branchless
/// `uextend`/`icmp`/`select` instructions jumping straight to `M`.
#[expect(
    clippy::too_many_lines,
    reason = "single-pass CFG/SSA diamond matcher and branchless select/setcc rewrite"
)]
pub(super) fn collapse_boolean_diamonds(ctx: &mut codegen::Context) -> bool {
    let has_candidate = ctx.func.layout.blocks().any(|blk| {
        ctx.func.layout.last_inst(blk).is_some_and(|t| {
            matches!(
                ctx.func.dfg.insts[t],
                InstructionData::Brif {
                    blocks: [b0, b1],
                    ..
                } if b0.len(&ctx.func.dfg.value_lists) == 0
                    && b1.len(&ctx.func.dfg.value_lists) == 0
            )
        })
    });
    if !has_candidate {
        return false;
    }

    let mut unique_pred: AHashMap<Block, Option<Block>> =
        AHashMap::with_hasher(CLIF_OPT_HASH_STATE);
    for blk in ctx.func.layout.blocks() {
        let mut pred_iter = ctx.cfg.pred_iter(blk);
        let single = pred_iter.next().and_then(|first| {
            let b0 = first.block;
            pred_iter.all(|p| p.block == b0).then_some(b0)
        });
        unique_pred.insert(blk, single);
    }
    let use_blocks = collect_value_use_blocks(ctx);

    let blocks_snapshot: Vec<Block> = ctx.func.layout.blocks().collect();
    let mut touched: AHashSet<Block> = AHashSet::with_hasher(CLIF_OPT_HASH_STATE);
    let mut any_changed = false;

    for pred in blocks_snapshot {
        if touched.contains(&pred) {
            continue;
        }
        let Some(term) = ctx.func.layout.last_inst(pred) else {
            continue;
        };
        let InstructionData::Brif {
            arg: cond_raw,
            blocks: [call_t, call_f],
            ..
        } = ctx.func.dfg.insts[term]
        else {
            continue;
        };
        if call_t.len(&ctx.func.dfg.value_lists) != 0 || call_f.len(&ctx.func.dfg.value_lists) != 0
        {
            continue;
        }
        let b_t = call_t.block(&ctx.func.dfg.value_lists);
        let b_f = call_f.block(&ctx.func.dfg.value_lists);
        if b_t == b_f
            || b_t == pred
            || b_f == pred
            || touched.contains(&b_t)
            || touched.contains(&b_f)
            || unique_pred.get(&b_t).copied().flatten() != Some(pred)
            || unique_pred.get(&b_f).copied().flatten() != Some(pred)
        {
            continue;
        }
        let (Some(term_t), Some(term_f)) = (
            ctx.func.layout.last_inst(b_t),
            ctx.func.layout.last_inst(b_f),
        ) else {
            continue;
        };
        let (
            InstructionData::Jump {
                destination: dest_t,
                ..
            },
            InstructionData::Jump {
                destination: dest_f,
                ..
            },
        ) = (ctx.func.dfg.insts[term_t], ctx.func.dfg.insts[term_f])
        else {
            continue;
        };
        let merge = dest_t.block(&ctx.func.dfg.value_lists);
        if merge != dest_f.block(&ctx.func.dfg.value_lists)
            || merge == pred
            || merge == b_t
            || merge == b_f
            || touched.contains(&merge)
        {
            continue;
        }

        // Verify both diamond arms contain only pure `Iconst`s not referenced outside their arm.
        let mut arm_ok = true;
        let mut arm_defs: AHashSet<Value> = AHashSet::with_hasher(CLIF_OPT_HASH_STATE);
        for (arm_blk, arm_term) in [(b_t, term_t), (b_f, term_f)] {
            for inst in ctx.func.layout.block_insts(arm_blk) {
                if inst == arm_term {
                    break;
                }
                if !matches!(
                    ctx.func.dfg.insts[inst],
                    InstructionData::UnaryImm {
                        opcode: Opcode::Iconst,
                        ..
                    }
                ) {
                    arm_ok = false;
                    break;
                }
                for &r in ctx.func.dfg.inst_results(inst) {
                    arm_defs.insert(r);
                    if use_blocks
                        .get(&r)
                        .is_some_and(|ubs| ubs.used_outside(arm_blk))
                    {
                        arm_ok = false;
                        break;
                    }
                }
                if !arm_ok {
                    break;
                }
            }
            if !arm_ok {
                break;
            }
        }
        if !arm_ok {
            continue;
        }

        let args_t: Vec<BlockArg> = dest_t.args(&ctx.func.dfg.value_lists).collect();
        let args_f: Vec<BlockArg> = dest_f.args(&ctx.func.dfg.value_lists).collect();
        if args_t.is_empty() || args_t.len() != args_f.len() {
            continue;
        }
        let mut plan: Vec<DiamondArg> = Vec::with_capacity(args_t.len());
        let mut diff_count = 0usize;
        let mut args_ok = true;
        for (&at, &af) in args_t.iter().zip(args_f.iter()) {
            let (BlockArg::Value(vt), BlockArg::Value(vf)) = (at, af) else {
                args_ok = false;
                break;
            };
            let rt = ctx.func.dfg.resolve_aliases(vt);
            let rf = ctx.func.dfg.resolve_aliases(vf);
            if rt == rf && !arm_defs.contains(&rt) {
                plan.push(DiamondArg::Shared(rt));
                continue;
            }
            let ty = ctx.func.dfg.value_type(rt);
            if !matches!(ty, types::I32 | types::I64) {
                args_ok = false;
                break;
            }
            let (Some(ct), Some(cf)) = (
                value_const_u64(&ctx.func, rt),
                value_const_u64(&ctx.func, rf),
            ) else {
                args_ok = false;
                break;
            };
            diff_count += 1;
            plan.push(DiamondArg::Consts(ty, ct, cf));
        }
        if !args_ok || diff_count == 0 || diff_count > 2 {
            continue;
        }

        let cond = ctx.func.dfg.resolve_aliases(cond_raw);
        let cond_ty = ctx.func.dfg.value_type(cond);
        let cond_is_01_i8 = cond_ty == types::I8
            && matches!(
                ctx.func.dfg.value_def(cond),
                ValueDef::Result(ci, 0)
                    if matches!(
                        ctx.func.dfg.insts[ci].opcode(),
                        Opcode::Icmp | Opcode::Fcmp
                    )
            );

        let mut new_args: Vec<BlockArg> = Vec::with_capacity(plan.len());
        for entry in plan {
            match entry {
                DiamondArg::Shared(v) => new_args.push(BlockArg::Value(v)),
                DiamondArg::Consts(ty, ct, cf) => {
                    let val = if cond_is_01_i8 && ct == 1 && cf == 0 {
                        let inst = ctx.func.dfg.make_inst(InstructionData::Unary {
                            opcode: Opcode::Uextend,
                            arg: cond,
                        });
                        ctx.func.layout.insert_inst(inst, term);
                        ctx.func.dfg.make_inst_results(inst, ty);
                        let Some(&v) = ctx.func.dfg.inst_results(inst).first() else {
                            continue;
                        };
                        v
                    } else if cond_is_01_i8 && ct == 0 && cf == 1 {
                        let z_inst = ctx.func.dfg.make_inst(InstructionData::UnaryImm {
                            opcode: Opcode::Iconst,
                            imm: 0i64.into(),
                        });
                        ctx.func.layout.insert_inst(z_inst, term);
                        ctx.func.dfg.make_inst_results(z_inst, types::I8);
                        let Some(&z) = ctx.func.dfg.inst_results(z_inst).first() else {
                            continue;
                        };
                        let inv_inst = ctx.func.dfg.make_inst(InstructionData::IntCompare {
                            opcode: Opcode::Icmp,
                            cond: IntCC::Equal,
                            args: [cond, z],
                        });
                        ctx.func.layout.insert_inst(inv_inst, term);
                        ctx.func.dfg.make_inst_results(inv_inst, types::I8);
                        let Some(&inv) = ctx.func.dfg.inst_results(inv_inst).first() else {
                            continue;
                        };
                        let ext_inst = ctx.func.dfg.make_inst(InstructionData::Unary {
                            opcode: Opcode::Uextend,
                            arg: inv,
                        });
                        ctx.func.layout.insert_inst(ext_inst, term);
                        ctx.func.dfg.make_inst_results(ext_inst, ty);
                        let Some(&v) = ctx.func.dfg.inst_results(ext_inst).first() else {
                            continue;
                        };
                        v
                    } else {
                        let it = ctx.func.dfg.make_inst(InstructionData::UnaryImm {
                            opcode: Opcode::Iconst,
                            imm: ct.cast_signed().into(),
                        });
                        ctx.func.layout.insert_inst(it, term);
                        ctx.func.dfg.make_inst_results(it, ty);
                        let Some(&vt) = ctx.func.dfg.inst_results(it).first() else {
                            continue;
                        };
                        let if_ = ctx.func.dfg.make_inst(InstructionData::UnaryImm {
                            opcode: Opcode::Iconst,
                            imm: cf.cast_signed().into(),
                        });
                        ctx.func.layout.insert_inst(if_, term);
                        ctx.func.dfg.make_inst_results(if_, ty);
                        let Some(&vf) = ctx.func.dfg.inst_results(if_).first() else {
                            continue;
                        };
                        let sel = ctx.func.dfg.make_inst(InstructionData::Ternary {
                            opcode: Opcode::Select,
                            args: [cond, vt, vf],
                        });
                        ctx.func.layout.insert_inst(sel, term);
                        ctx.func.dfg.make_inst_results(sel, ty);
                        let Some(&v) = ctx.func.dfg.inst_results(sel).first() else {
                            continue;
                        };
                        v
                    };
                    new_args.push(BlockArg::Value(val));
                }
            }
        }
        let new_bc = ctx.func.dfg.block_call(merge, &new_args);
        ctx.func.dfg.insts[term] = InstructionData::Jump {
            opcode: Opcode::Jump,
            destination: new_bc,
        };
        touched.insert(pred);
        touched.insert(b_t);
        touched.insert(b_f);
        touched.insert(merge);
        any_changed = true;
    }

    any_changed
}
