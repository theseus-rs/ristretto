//! Cranelift CLIF-to-WebAssembly backend for [`FastCompiler`](super::FastCompiler).
//!
//! Uses Cranelift's target-independent mid-end optimization pipeline (CFG/domtree, unreachable
//! code elimination, constant phi removal, alias resolution, and full `egraph` GVN/LICM/DCE/folding
//! at Tier-2) followed by structured control-flow lowering ([`mod@cfg`], [`lower`]) and WebAssembly 3.0
//! binary encoding ([`emit`]).

pub(crate) mod cfg;
pub(crate) mod emit;
pub(crate) mod lower;

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{FastIcTable, FastValueKind};
use crate::fast::arena::HelperDecls;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen;
use cranelift::codegen::control::ControlPlane;
use cranelift::codegen::ir::condcodes::IntCC;
use cranelift::codegen::ir::{
    Block, BlockArg, BlockCall, Inst, InstructionData, Opcode, Type, Value, ValueDef, types,
};
use cranelift::codegen::isa::{CallConv, TargetFrontendConfig};
use cranelift::codegen::settings::{self, Configurable, Flags, FlagsOrIsa};
use std::sync::Arc;
use target_lexicon::PointerWidth;

pub(crate) use lower::WasmEmitOptions;

/// Compiled standalone WebAssembly module and associated runtime metadata produced by the
/// CLIF-to-Wasm backend.
///
/// Returned by [`FastCompiler::compile_wasm_bytes_with_inliner`](super::FastCompiler::compile_wasm_bytes_with_inliner)
/// and its OSR/trampoline counterparts for both live `wasm32` instantiation and offline Wasmtime
/// verification tests.
#[derive(Clone, Debug)]
pub struct CompiledWasmModule {
    /// Standalone WebAssembly binary bytes exporting its entry function as `"f"`.
    pub wasm_bytes: Vec<u8>,
    /// JVM argument slot kinds matching the compiled fast-JIT ABI.
    pub arg_kinds: Vec<FastValueKind>,
    /// JVM return value kind.
    pub return_kind: FastValueKind,
    /// Per-function inline-cache and deoptimization metadata table.
    pub ic_table: Arc<FastIcTable>,
    /// Compilation tier (`1` = `OptLevel::None`, `2` = `OptLevel::Speed`).
    pub tier: u8,
}

/// Target configuration for Cranelift's target-independent mid-end and CLIF-to-Wasm lowering.
#[derive(Clone)]
pub(crate) struct Wasm32Target {
    flags: Flags,
    is_tier2: bool,
}

impl std::fmt::Debug for Wasm32Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wasm32Target")
            .field("opt_level", &self.flags.opt_level())
            .field("is_tier2", &self.is_tier2)
            .finish_non_exhaustive()
    }
}

impl Wasm32Target {
    /// Builds a `Wasm32Target` configured with Cranelift's SSA `egraph` mid-end (`opt_level =
    /// speed`, enabled for all Tier-2 functions and bounded Tier-1 functions so megamorphic
    /// leaf callees get full GVN/folding/DCE on first compile without slowing huge cold `<clinit>`s).
    pub(crate) fn for_tier(is_tier2: bool) -> Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("opt_level", "speed")
            .map_err(|e| InternalError(format!("failed to set wasm opt_level=speed: {e}")))?;
        flag_builder
            .set("enable_alias_analysis", "true")
            .map_err(|e| InternalError(format!("failed to set enable_alias_analysis: {e}")))?;
        flag_builder
            .set(
                "enable_verifier",
                if cfg!(debug_assertions) {
                    "true"
                } else {
                    "false"
                },
            )
            .map_err(|e| InternalError(format!("failed to set enable_verifier: {e}")))?;
        Ok(Self {
            flags: Flags::new(flag_builder),
            is_tier2,
        })
    }

    /// Returns the Cranelift [`Flags`] configured for this tier.
    #[inline]
    pub(crate) const fn flags(&self) -> &Flags {
        &self.flags
    }

    /// Returns the 32-bit little-endian [`TargetFrontendConfig`] for `wasm32`.
    #[inline]
    pub(crate) const fn frontend_config() -> TargetFrontendConfig {
        TargetFrontendConfig {
            default_call_conv: CallConv::SystemV,
            pointer_width: PointerWidth::U32,
            page_size_align_log2: 16,
        }
    }
}

/// Unified target handle passed through [`FastCompiler`](super::FastCompiler) IR construction so
/// native 64-bit ISAs and the 32-bit Wasm backend share the exact same bytecode-to-CLIF frontend.
#[derive(Clone, Copy)]
pub(crate) enum CompileTarget<'a> {
    #[cfg(not(target_family = "wasm"))]
    Native(&'a dyn codegen::isa::TargetIsa),
    Wasm32(&'a Wasm32Target),
}

impl<'a> CompileTarget<'a> {
    #[inline]
    pub(crate) fn name(self) -> &'static str {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => isa.name(),
            Self::Wasm32(_) => "wasm32",
        }
    }

    #[inline]
    pub(crate) fn pointer_type(self) -> Type {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => isa.pointer_type(),
            Self::Wasm32(_) => types::I32,
        }
    }

    #[inline]
    pub(crate) fn default_call_conv(self) -> CallConv {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => isa.default_call_conv(),
            Self::Wasm32(_) => CallConv::SystemV,
        }
    }

    #[inline]
    pub(crate) fn frontend_config(self) -> TargetFrontendConfig {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => isa.frontend_config(),
            Self::Wasm32(_) => Wasm32Target::frontend_config(),
        }
    }

    #[inline]
    pub(crate) fn has_native_fma(self) -> bool {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => isa.has_native_fma(),
            Self::Wasm32(_) => false,
        }
    }

    #[inline]
    pub(crate) fn flags_or_isa(self) -> FlagsOrIsa<'a> {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => FlagsOrIsa::from(isa),
            Self::Wasm32(wasm) => FlagsOrIsa::from(wasm.flags()),
        }
    }

    #[inline]
    pub(crate) fn supports_simd_128(self) -> bool {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Self::Native(isa) => match isa.name() {
                "aarch64" | "x64" => true,
                "riscv64" => isa
                    .isa_flags()
                    .iter()
                    .any(|f| f.name == "has_v" && f.as_bool() == Some(true)),
                _ => false,
            },
            // VectorSupport IR lowering currently emits 64-bit heap offsets; scalar/loop codegen
            // on wasm32 still lowers any v128 CLIF instructions natively to Wasm SIMD128.
            Self::Wasm32(_) => false,
        }
    }
}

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
fn prune_redundant_branches(ctx: &mut codegen::Context) -> bool {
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

/// General-purpose constant-parameter jump threading: redirects predecessors passing compile-time
/// constants (e.g. folded `static final` enum or boolean return values from inlined callees)
/// straight past pure merge-and-branch blocks to the statically taken successor.
#[expect(
    clippy::too_many_lines,
    reason = "single-pass CFG/SSA jump-threading analysis and dominance-preserving edge rewrite"
)]
fn thread_constant_branches(ctx: &mut codegen::Context) -> bool {
    let mut unique_pred: AHashMap<Block, Option<Block>> = AHashMap::default();
    let mut use_blocks: AHashMap<Value, AHashSet<Block>> = AHashMap::default();

    for blk in ctx.func.layout.blocks() {
        let mut pred_iter = ctx.cfg.pred_iter(blk);
        let single = pred_iter.next().and_then(|first| {
            let b0 = first.block;
            pred_iter.all(|p| p.block == b0).then_some(b0)
        });
        unique_pred.insert(blk, single);

        for inst in ctx.func.layout.block_insts(blk) {
            for &v in ctx.func.dfg.inst_args(inst) {
                use_blocks
                    .entry(ctx.func.dfg.resolve_aliases(v))
                    .or_default()
                    .insert(blk);
            }
            for bc in ctx.func.dfg.insts[inst]
                .branch_destination(&ctx.func.dfg.jump_tables, &ctx.func.dfg.exception_tables)
            {
                for a in bc.args(&ctx.func.dfg.value_lists) {
                    if let BlockArg::Value(v) = a {
                        use_blocks
                            .entry(ctx.func.dfg.resolve_aliases(v))
                            .or_default()
                            .insert(blk);
                    }
                }
            }
        }
    }

    let blocks_snapshot: Vec<Block> = ctx.func.layout.blocks().collect();
    let mut touched: AHashSet<Block> = AHashSet::default();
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
        let local_def_set: AHashSet<Value> = local_defs.iter().copied().collect();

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
            for &u in ublks {
                if u == blk {
                    continue;
                }
                if t_exclusive && ctx.domtree.dominates(t_blk, u, &ctx.func.layout) {
                    used_t = true;
                } else if f_exclusive && ctx.domtree.dominates(f_blk, u, &ctx.func.layout) {
                    used_f = true;
                } else {
                    escapes_valid = false;
                    break;
                }
            }
            if !escapes_valid {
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
                let mut param_map: AHashMap<Value, Value> = AHashMap::with_capacity(params_b.len());
                let mut const_env: AHashMap<Value, u64> = AHashMap::default();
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

/// Runs Cranelift's target-independent mid-end optimizer on `ctx` using `target`'s flags.
pub(crate) fn optimize_clif(ctx: &mut codegen::Context, target: &Wasm32Target) -> Result<()> {
    let flags = target.flags();
    ctx.compute_cfg();
    ctx.compute_domtree();
    ctx.verify_if(flags)
        .map_err(|e| InternalError(format!("Wasm CLIF verification failed: {e}")))?;
    ctx.eliminate_unreachable_code(flags)
        .map_err(|e| InternalError(format!("Wasm CLIF unreachable elimination failed: {e}")))?;
    ctx.remove_constant_phis(flags)
        .map_err(|e| InternalError(format!("Wasm CLIF constant-phi removal failed: {e}")))?;
    ctx.func.dfg.resolve_all_aliases();

    if target.is_tier2 || ctx.func.dfg.num_insts() <= 4096 {
        let mut ctrl_plane = ControlPlane::default();
        ctx.egraph_pass(flags, &mut ctrl_plane)
            .map_err(|e| InternalError(format!("Wasm CLIF egraph optimization failed: {e}")))?;
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags)
            .map_err(|e| InternalError(format!("Wasm CLIF post-egraph cleanup failed: {e}")))?;
        ctx.func.dfg.resolve_all_aliases();
    }

    if prune_redundant_branches(ctx) {
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags).map_err(|e| {
            InternalError(format!("Wasm CLIF post-branch-prune cleanup failed: {e}"))
        })?;
        ctx.remove_constant_phis(flags).map_err(|e| {
            InternalError(format!(
                "Wasm CLIF post-branch-prune phi cleanup failed: {e}"
            ))
        })?;
        ctx.func.dfg.resolve_all_aliases();
    }

    for _ in 0..3 {
        if !thread_constant_branches(ctx) {
            break;
        }
        ctx.compute_cfg();
        ctx.compute_domtree();
        ctx.eliminate_unreachable_code(flags).map_err(|e| {
            InternalError(format!("Wasm CLIF post-jump-thread cleanup failed: {e}"))
        })?;
        ctx.remove_constant_phis(flags).map_err(|e| {
            InternalError(format!(
                "Wasm CLIF post-jump-thread phi cleanup failed: {e}"
            ))
        })?;
        ctx.func.dfg.resolve_all_aliases();
        ctx.verify_if(flags).map_err(|e| {
            InternalError(format!(
                "Wasm CLIF post-jump-thread verification failed: {e}"
            ))
        })?;
    }

    Ok(())
}

/// Optimizes `ctx` with Cranelift's mid-end and lowers the resulting CLIF function into a
/// standalone WebAssembly binary module (`.wasm`).
pub(crate) fn compile_clif_to_wasm(
    ctx: &mut codegen::Context,
    target: &Wasm32Target,
    helper_decls: &HelperDecls,
    helper_slots: &AHashMap<&'static str, u32>,
    options: WasmEmitOptions,
) -> Result<Vec<u8>> {
    optimize_clif(ctx, target)?;
    lower::lower_function_to_wasm(&ctx.func, &ctx.domtree, helper_decls, helper_slots, options)
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use cranelift::codegen::ir::{
        AbiParam, AtomicRmwOp, BlockArg, MemFlagsData, Signature, UserFuncName, condcodes::IntCC,
    };
    use cranelift::frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift::prelude::InstBuilder;
    use wasmparser::{Operator, Parser, Payload, Validator, WasmFeatures};
    use wasmtime::{
        Config, Engine, Func, Instance, Memory, MemoryType, Module, Ref, RefType, Store, Table,
        TableType,
    };

    fn map_err<T, E: std::fmt::Display>(res: std::result::Result<T, E>) -> Result<T> {
        res.map_err(|e| InternalError(e.to_string()))
    }

    fn make_test_env(pages: u32, table_size: u32) -> Result<(Engine, Store<()>, Memory, Table)> {
        let mut config = Config::new();
        config.wasm_simd(true);
        config.wasm_tail_call(true);
        config.wasm_exceptions(true);
        let engine = map_err(Engine::new(&config))?;
        let mut store = Store::new(&engine, ());
        let mem_ty = map_err(MemoryType::new(pages, None))?;
        let memory = map_err(Memory::new(&mut store, mem_ty))?;
        let tbl_ty = map_err(TableType::new(RefType::FUNCREF, table_size, None))?;
        let table = map_err(Table::new(&mut store, tbl_ty, Ref::Func(None)))?;
        Ok((engine, store, memory, table))
    }

    fn param(b: &FunctionBuilder<'_>, blk: Block, idx: usize) -> Result<Value> {
        b.block_params(blk)
            .get(idx)
            .copied()
            .ok_or_else(|| InternalError(format!("missing block param {idx}")))
    }

    fn first_result(b: &FunctionBuilder<'_>, inst: Inst) -> Result<Value> {
        b.inst_results(inst)
            .first()
            .copied()
            .ok_or_else(|| InternalError("missing instruction result".to_owned()))
    }

    fn validate_and_instantiate(
        engine: &Engine,
        store: &mut Store<()>,
        memory: Memory,
        table: Table,
        wasm_bytes: &[u8],
    ) -> Result<Func> {
        let mut validator = Validator::new_with_features(WasmFeatures::all());
        map_err(validator.validate_all(wasm_bytes))?;
        let module = map_err(Module::new(engine, wasm_bytes))?;
        let mut imports = Vec::new();
        for imp in module.imports() {
            match (imp.module(), imp.name()) {
                ("env", "memory") => imports.push(memory.into()),
                ("env", "__indirect_function_table") => imports.push(table.into()),
                (m, n) => return Err(InternalError(format!("unexpected import {m}.{n}"))),
            }
        }
        let inst = map_err(Instance::new(&mut *store, &module, &imports))?;
        inst.get_func(&mut *store, "f")
            .ok_or_else(|| InternalError("missing export f".to_owned()))
    }

    #[test]
    fn cross_module_call_indirect_and_return_call_indirect_deep_tail_recursion() -> Result<()> {
        let (engine, mut store, memory, table) = make_test_env(4, 32)?;
        let target = Wasm32Target::for_tier(true)?;
        let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
        let empty_slots = AHashMap::default();
        let opts = WasmEmitOptions {
            enable_exc_tag: false,
        };

        // Module A (slot 1): tail-recursive countdown `(n: i32, acc: i64, self_slot: i32) -> i64`:
        //   if n == 0 { return acc; } else { return call_indirect(self_slot, n - 1, acc + n, self_slot); }
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I64));

        let mut ctx_a = codegen::Context::new();
        ctx_a.func.signature = sig.clone();
        ctx_a.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx_a.func, &mut fbc);
            let entry = b.create_block();
            let base = b.create_block();
            let rec = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            b.seal_block(entry);
            let (n, acc, slot) = (
                param(&b, entry, 0)?,
                param(&b, entry, 1)?,
                param(&b, entry, 2)?,
            );
            let is_zero = b.ins().icmp_imm_s(IntCC::Equal, n, 0);
            b.ins().brif(is_zero, base, &[], rec, &[]);

            b.switch_to_block(base);
            b.seal_block(base);
            b.ins().return_(&[acc]);

            b.switch_to_block(rec);
            b.seal_block(rec);
            let sig_ref = b.import_signature(sig.clone());
            let n_minus = b.ins().iadd_imm_s(n, -1);
            let n64 = b.ins().sextend(types::I64, n);
            let next_acc = b.ins().iadd(acc, n64);
            let call = b
                .ins()
                .call_indirect(sig_ref, slot, &[n_minus, next_acc, slot]);
            let res = first_result(&b, call)?;
            b.ins().return_(&[res]);
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm_a = compile_clif_to_wasm(&mut ctx_a, &target, &helpers, &empty_slots, opts)?;
        // Verify our tail-call peephole emitted a real `ReturnCallIndirect` instruction!
        let mut saw_return_call_indirect = false;
        for payload in Parser::new(0).parse_all(&wasm_a) {
            if let Ok(Payload::CodeSectionEntry(body)) = payload {
                for op in map_err(body.get_operators_reader())? {
                    if matches!(op, Ok(Operator::ReturnCallIndirect { .. })) {
                        saw_return_call_indirect = true;
                    }
                }
            }
        }
        assert!(
            saw_return_call_indirect,
            "expected tail-call peephole to emit return_call_indirect"
        );

        let fn_a = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_a)?;
        map_err(table.set(&mut store, 1, Ref::Func(Some(fn_a))))?;

        // Module B (slot 2): cross-module caller invoking Module A at slot 1!
        let mut sig_b = Signature::new(CallConv::SystemV);
        sig_b.params.push(AbiParam::new(types::I32));
        sig_b.returns.push(AbiParam::new(types::I64));
        let mut ctx_b = codegen::Context::new();
        ctx_b.func.signature = sig_b;
        ctx_b.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx_b.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            b.seal_block(entry);
            let n = param(&b, entry, 0)?;
            let sig_a_ref = b.import_signature(sig);
            let slot_a = b.ins().iconst(types::I32, 1);
            let zero = b.ins().iconst(types::I64, 0);
            let call = b.ins().call_indirect(sig_a_ref, slot_a, &[n, zero, slot_a]);
            let res = first_result(&b, call)?;
            b.ins().return_(&[res]);
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm_b = compile_clif_to_wasm(&mut ctx_b, &target, &helpers, &empty_slots, opts)?;
        let fn_b = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_b)?;

        // Execute 50,000 deep tail calls across Module B -> Module A (would stack-overflow without tail calls!).
        let typed_b = map_err(fn_b.typed::<i32, i64>(&store))?;
        let n = 50_000i32;
        let expected = i64::from(n) * i64::from(n + 1) / 2;
        assert_eq!(map_err(typed_b.call(&mut store, n))?, expected);
        Ok(())
    }

    #[test]
    fn irreducible_multi_entry_loop_executes_correctly() -> Result<()> {
        let (engine, mut store, memory, table) = make_test_env(2, 8)?;
        let target = Wasm32Target::for_tier(true)?;
        let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
        let empty_slots = AHashMap::default();

        // Irreducible CFG:
        //   entry(which, n): if which == 0 -> L1(n, 0) else -> L2(n, 100)
        //   L1(k, acc): if k <= 0 -> exit(acc) else -> L2(k - 1, acc + 1)
        //   L2(k, acc): if k <= 0 -> exit(acc) else -> L1(k - 1, acc + 10)
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            let l1 = b.create_block();
            let l2 = b.create_block();
            let l1_body = b.create_block();
            let l2_body = b.create_block();
            let exit = b.create_block();

            b.append_block_params_for_function_params(entry);
            b.append_block_param(l1, types::I32);
            b.append_block_param(l1, types::I32);
            b.append_block_param(l2, types::I32);
            b.append_block_param(l2, types::I32);
            b.append_block_param(exit, types::I32);

            b.switch_to_block(entry);
            let (which, n) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
            let c0 = b.ins().iconst(types::I32, 0);
            let c100 = b.ins().iconst(types::I32, 100);
            let is_zero = b.ins().icmp_imm_s(IntCC::Equal, which, 0);
            b.ins().brif(
                is_zero,
                l1,
                &[BlockArg::Value(n), BlockArg::Value(c0)],
                l2,
                &[BlockArg::Value(n), BlockArg::Value(c100)],
            );

            b.switch_to_block(l1);
            let (k1, a1) = (param(&b, l1, 0)?, param(&b, l1, 1)?);
            let done1 = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, k1, 0);
            b.ins()
                .brif(done1, exit, &[BlockArg::Value(a1)], l1_body, &[]);

            b.switch_to_block(l1_body);
            let k1_next = b.ins().iadd_imm_s(k1, -1);
            let a1_next = b.ins().iadd_imm_s(a1, 1);
            b.ins()
                .jump(l2, &[BlockArg::Value(k1_next), BlockArg::Value(a1_next)]);

            b.switch_to_block(l2);
            let (k2, a2) = (param(&b, l2, 0)?, param(&b, l2, 1)?);
            let done2 = b.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, k2, 0);
            b.ins()
                .brif(done2, exit, &[BlockArg::Value(a2)], l2_body, &[]);

            b.switch_to_block(l2_body);
            let k2_next = b.ins().iadd_imm_s(k2, -1);
            let a2_next = b.ins().iadd_imm_s(a2, 10);
            b.ins()
                .jump(l1, &[BlockArg::Value(k2_next), BlockArg::Value(a2_next)]);

            b.switch_to_block(exit);
            let res = param(&b, exit, 0)?;
            b.ins().return_(&[res]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }

        let wasm = compile_clif_to_wasm(
            &mut ctx,
            &target,
            &helpers,
            &empty_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let f = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(f.typed::<(i32, i32), i32>(&store))?;
        // which=0, n=4: L1(+1)->L2(+10)->L1(+1)->L2(+10)->L1(done) = 22
        assert_eq!(map_err(typed.call(&mut store, (0, 4)))?, 22);
        // which=1, n=3: 100 + L2(+10)->L1(+1)->L2(+10)->L1(done) = 121
        assert_eq!(map_err(typed.call(&mut store, (1, 3)))?, 121);
        Ok(())
    }

    #[test]
    fn simd128_executes_in_wasmtime() -> Result<()> {
        let (engine, mut store, memory, table) = make_test_env(2, 8)?;
        let target = Wasm32Target::for_tier(true)?;
        let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
        let empty_slots = AHashMap::default();

        // SIMD128: load two I32X4 vectors from [ptr0], [ptr1], compute (a + b) * splat(3), store to [dst], return lane 2.
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            b.seal_block(entry);
            let (p0, p1, dst) = (
                param(&b, entry, 0)?,
                param(&b, entry, 1)?,
                param(&b, entry, 2)?,
            );
            let v0 = b.ins().load(types::I32X4, MemFlagsData::trusted(), p0, 0);
            let v1 = b.ins().load(types::I32X4, MemFlagsData::trusted(), p1, 0);
            let sum = b.ins().iadd(v0, v1);
            let c3 = b.ins().iconst(types::I32, 3);
            let splat3 = b.ins().splat(types::I32X4, c3);
            let prod = b.ins().imul(sum, splat3);
            b.ins().store(MemFlagsData::trusted(), prod, dst, 0);
            let lane2 = b.ins().extractlane(prod, 2);
            b.ins().return_(&[lane2]);
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm_simd = compile_clif_to_wasm(
            &mut ctx,
            &target,
            &helpers,
            &empty_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let f_simd = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_simd)?;
        let a_vals: [i32; 4] = [1, 2, 3, 4];
        let b_vals: [i32; 4] = [10, 20, 30, 40];
        for (i, &v) in a_vals.iter().enumerate() {
            map_err(memory.write(&mut store, 0x100 + i * 4, &v.to_le_bytes()))?;
        }
        for (i, &v) in b_vals.iter().enumerate() {
            map_err(memory.write(&mut store, 0x120 + i * 4, &v.to_le_bytes()))?;
        }
        let typed_simd = map_err(f_simd.typed::<(i32, i32, i32), i32>(&store))?;
        let lane2 = map_err(typed_simd.call(&mut store, (0x100, 0x120, 0x140)))?;
        assert_eq!(lane2, (3 + 30) * 3);
        let mut out = [0u8; 16];
        map_err(memory.read(&store, 0x140, &mut out))?;
        let mut got = [0i32; 4];
        let (chunks, _) = out.as_chunks::<4>();
        for (slot, &chunk) in got.iter_mut().zip(chunks) {
            *slot = i32::from_le_bytes(chunk);
        }
        assert_eq!(got, [33, 66, 99, 132]);
        Ok(())
    }

    #[test]
    fn atomics_execute_in_wasmtime() -> Result<()> {
        let (engine, mut store, memory, table) = make_test_env(2, 8)?;
        let target = Wasm32Target::for_tier(true)?;
        let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
        let empty_slots = AHashMap::default();

        // Atomic RMW Add + Atomic CAS on I64
        let mut sig_at = Signature::new(CallConv::SystemV);
        sig_at.params.push(AbiParam::new(types::I32));
        sig_at.returns.push(AbiParam::new(types::I64));
        let mut ctx_at = codegen::Context::new();
        ctx_at.func.signature = sig_at;
        ctx_at.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx_at.func, &mut fbc);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            b.seal_block(entry);
            let addr = param(&b, entry, 0)?;
            let inc = b.ins().iconst(types::I64, 5);
            let prev = b.ins().atomic_rmw(
                types::I64,
                MemFlagsData::trusted(),
                AtomicRmwOp::Add,
                addr,
                inc,
            );
            let expected = b.ins().iadd_imm_s(prev, 5);
            let replacement = b.ins().iconst(types::I64, 777);
            let cas_old = b
                .ins()
                .atomic_cas(MemFlagsData::trusted(), addr, expected, replacement);
            b.ins().return_(&[cas_old]);
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm_at = compile_clif_to_wasm(
            &mut ctx_at,
            &target,
            &helpers,
            &empty_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let f_at = validate_and_instantiate(&engine, &mut store, memory, table, &wasm_at)?;
        map_err(memory.write(&mut store, 0x200, &100i64.to_le_bytes()))?;
        let typed_at = map_err(f_at.typed::<i32, i64>(&store))?;
        assert_eq!(map_err(typed_at.call(&mut store, 0x200))?, 105);
        let mut buf = [0u8; 8];
        map_err(memory.read(&store, 0x200, &mut buf))?;
        assert_eq!(i64::from_le_bytes(buf), 777);
        Ok(())
    }

    #[test]
    fn thread_constant_branches_eliminates_merge_sentinel_dispatch() -> Result<()> {
        // Mirrors an inlined enum-returning dispatch loop:
        //   case 0 -> returns sentinel 0x1000 (continue path)
        //   case 1 -> returns non-sentinel 0x2000 (exit path, returning the reduced value)
        //   case 2 -> returns dynamic param (must still flow through merge_blk)
        let target = Wasm32Target::for_tier(true)?;
        let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
        let empty_slots = AHashMap::default();
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I32));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let entry = b.create_block();
            let case0 = b.create_block();
            let case1 = b.create_block();
            let case2 = b.create_block();
            let merge = b.create_block();
            let exit_blk = b.create_block();
            let cont_blk = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.append_block_param(merge, types::I64);
            b.switch_to_block(entry);
            let (tag, dyn_v) = (param(&b, entry, 0)?, param(&b, entry, 1)?);
            let is0 = b.ins().icmp_imm_s(IntCC::Equal, tag, 0);
            let check1 = b.create_block();
            b.ins().brif(is0, case0, &[], check1, &[]);
            b.switch_to_block(check1);
            let is1 = b.ins().icmp_imm_s(IntCC::Equal, tag, 1);
            b.ins().brif(is1, case1, &[], case2, &[]);

            b.switch_to_block(case0);
            let c_none = b.ins().iconst(types::I64, 0x1000);
            b.ins().jump(merge, &[BlockArg::Value(c_none)]);

            b.switch_to_block(case1);
            let c_exit = b.ins().iconst(types::I64, 0x2000);
            b.ins().jump(merge, &[BlockArg::Value(c_exit)]);

            b.switch_to_block(case2);
            b.ins().jump(merge, &[BlockArg::Value(dyn_v)]);

            b.switch_to_block(merge);
            let ret64 = param(&b, merge, 0)?;
            let ret32 = b.ins().ireduce(types::I32, ret64);
            let sentinel = b.ins().iconst(types::I32, 0x1000);
            let is_ne = b.ins().icmp(IntCC::NotEqual, ret32, sentinel);
            b.ins().brif(is_ne, exit_blk, &[], cont_blk, &[]);

            b.switch_to_block(cont_blk);
            let c99 = b.ins().iconst(types::I32, 99);
            b.ins().return_(&[c99]);

            b.switch_to_block(exit_blk);
            b.ins().return_(&[ret32]);

            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(
            &mut ctx,
            &target,
            &helpers,
            &empty_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let (engine, mut store, memory, table) = make_test_env(2, 8)?;
        let func = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        let typed = map_err(func.typed::<(i32, i64), i32>(&store))?;
        assert_eq!(map_err(typed.call(&mut store, (0, 0)))?, 99);
        assert_eq!(map_err(typed.call(&mut store, (1, 0)))?, 0x2000);
        assert_eq!(map_err(typed.call(&mut store, (2, 0x1000)))?, 99);
        assert_eq!(map_err(typed.call(&mut store, (2, 0x3333)))?, 0x3333);
        Ok(())
    }

    #[test]
    fn materialized_iadd_does_not_read_recycled_base_local() -> Result<()> {
        // Regression test: `base = ireduce(p0)` is used in `b0` to compute materialized
        // `addr = iadd(base, 16)` (used across multiple blocks). After `base`'s last direct use
        // in `b0`, `b1` allocates a fresh temporary that may recycle `base`'s Wasm local slot,
        // and `b2` loads/stores via `addr`. Lowering must NOT bypass `addr` to read `base`'s
        // recycled local!
        let target = Wasm32Target::for_tier(true)?;
        let helpers = HelperDecls::for_target(CompileTarget::Wasm32(&target))?;
        let empty_slots = AHashMap::default();
        let mut sig = Signature::new(CallConv::SystemV);
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I32));
        sig.returns.push(AbiParam::new(types::I32));
        let mut ctx = codegen::Context::new();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::default();
        {
            let mut fbc = FunctionBuilderContext::new();
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fbc);
            let b0 = b.create_block();
            let b1 = b.create_block();
            let b2 = b.create_block();
            b.append_block_params_for_function_params(b0);
            b.switch_to_block(b0);
            let (p0, p1) = (param(&b, b0, 0)?, param(&b, b0, 1)?);
            let base = b.ins().ireduce(types::I32, p0);
            let addr = b.ins().iadd_imm_s(base, 16);
            let first = b.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
            let cond = b.ins().icmp_imm_s(IntCC::NotEqual, p1, 0);
            b.ins().brif(cond, b1, &[], b2, &[]);

            b.switch_to_block(b1);
            // Force a fresh i32 temporary in `b1` after `base`'s last direct use in `b0`.
            let clobber = b.ins().iadd_imm_s(p1, 0x1234_5678);
            b.ins().store(MemFlagsData::trusted(), clobber, addr, 0);
            b.ins().jump(b2, &[]);

            b.switch_to_block(b2);
            let second = b.ins().load(types::I32, MemFlagsData::trusted(), addr, 0);
            let sum = b.ins().iadd(first, second);
            b.ins().return_(&[sum]);
            b.seal_all_blocks();
            b.finalize(Wasm32Target::frontend_config());
        }
        let wasm = compile_clif_to_wasm(
            &mut ctx,
            &target,
            &helpers,
            &empty_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let (engine, mut store, memory, table) = make_test_env(2, 8)?;
        let func = validate_and_instantiate(&engine, &mut store, memory, table, &wasm)?;
        map_err(memory.write(&mut store, 0x210, &10i32.to_le_bytes()))?;
        let typed = map_err(func.typed::<(i64, i32), i32>(&store))?;
        let got = map_err(typed.call(&mut store, (0x200, 1)))?;
        assert_eq!(got, 10 + (1 + 0x1234_5678));
        Ok(())
    }
}
