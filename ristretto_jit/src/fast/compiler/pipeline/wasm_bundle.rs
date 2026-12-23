//! Multi-function WebAssembly bundling and pure fast-leaf CLIF companion derivation.

use super::super::{FastCompiler, InlineProvider, WasmBundleCollector};
use super::ir_builder::build_fast_ir;
use super::{BuiltFastIr, BundleEntryFacts};
use crate::Result;
use crate::fast::abi::{FastIcTable, FastValueKind, FlatHeapAbi};
use crate::fast::arena::HelperDecls;
use crate::fast::wasm_backend::{
    CompileTarget, Wasm32Target, WasmEmitOptions, compile_clif_bundle_to_wasm, compile_clif_to_wasm,
};
use ahash::{AHashMap, AHashSet};
use cranelift::prelude::*;
use ristretto_classfile::{ClassFile, Method};
use std::sync::Arc;

/// Returns `true` if `data` cannot execute inside a pure fast-leaf companion function (`H_fast`)
/// and must instead force a bailout back to the full bundled callee.
fn is_fast_leaf_bailout_inst(data: &codegen::ir::InstructionData) -> bool {
    use codegen::ir::{InstructionData, Opcode};
    let op = data.opcode();
    if op.is_call() {
        return true;
    }
    if matches!(
        data,
        InstructionData::StackAddr { .. }
            | InstructionData::DynamicStackAddr { .. }
            | InstructionData::AtomicRmw { .. }
            | InstructionData::AtomicCas { .. }
            | InstructionData::Trap { .. }
            | InstructionData::CondTrap { .. }
    ) {
        return true;
    }
    if op.is_return() || op.is_branch() {
        return false;
    }
    if op.other_side_effects()
        || matches!(
            op,
            Opcode::StackAddr
                | Opcode::DynamicStackAddr
                | Opcode::AtomicLoad
                | Opcode::AtomicStore
                | Opcode::Fence
                | Opcode::Sdiv
                | Opcode::Udiv
                | Opcode::Srem
                | Opcode::Urem
        )
    {
        return true;
    }
    op.can_trap() && !op.can_load() && !op.can_store()
}

/// Derives a pure, call-free, stack-slot-free fast-leaf companion (`H_fast`) from a loop-free
/// bundled Wasm callee's CLIF IR.
///
/// Cold blocks containing calls, throws, traps, atomics, stack-slot accesses, or stores that
/// could reach a bailout block are replaced at their CFG boundary by a bailout sentinel return
/// (`-1i64` for `Int`/`Object` where normal 32-bit returns are zero-extended to non-negative `i64`;
/// `1i32` for `Void` where normal returns are `0i32`). Because no write can reach any bailout
/// block, re-executing the full callee on bailout is 100% observationally equivalent.
#[expect(
    clippy::too_many_lines,
    reason = "self-contained CLIF bailout-fixpoint analysis, acyclicity check, and IR rewrite"
)]
pub(crate) fn try_derive_fast_leaf_clif(
    func: &codegen::ir::Function,
    return_kind: FastValueKind,
    wasm_target: &Wasm32Target,
) -> Option<codegen::Context> {
    use codegen::cursor::{Cursor, FuncCursor};
    use codegen::ir::Opcode;

    const MAX_FAST_LEAF_INSTS: usize = 1_600;

    match return_kind {
        FastValueKind::Void => {
            if !func.signature.returns.is_empty() {
                return None;
            }
        }
        FastValueKind::Int | FastValueKind::Object => {
            if func.signature.returns.len() != 1
                || func.signature.returns[0].value_type != types::I32
            {
                return None;
            }
        }
        _ => return None,
    }

    let entry_block = func.layout.entry_block()?;
    let all_blocks: Vec<Block> = func.layout.blocks().collect();
    let mut succs: AHashMap<Block, Vec<Block>> = AHashMap::with_capacity(all_blocks.len());
    let mut ends_in_return: AHashSet<Block> = AHashSet::default();
    let mut has_store: AHashSet<Block> = AHashSet::default();
    let mut is_bailout: AHashSet<Block> = AHashSet::default();
    let mut inst_counts: AHashMap<Block, usize> = AHashMap::with_capacity(all_blocks.len());

    for &blk in &all_blocks {
        let mut count = 0usize;
        let mut blk_bailout = false;
        let mut blk_store = false;
        let mut last_inst = None;
        for inst in func.layout.block_insts(blk) {
            count += 1;
            last_inst = Some(inst);
            let data = &func.dfg.insts[inst];
            if is_fast_leaf_bailout_inst(data) {
                blk_bailout = true;
            }
            if data.opcode().can_store() {
                blk_store = true;
            }
        }
        inst_counts.insert(blk, count);
        let mut blk_succs = Vec::new();
        let mut is_ret = false;
        if let Some(term) = last_inst {
            let term_data = &func.dfg.insts[term];
            if term_data.opcode() == Opcode::Return {
                is_ret = true;
            } else {
                for bc in
                    term_data.branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
                {
                    let dst = bc.block(&func.dfg.value_lists);
                    if !blk_succs.contains(&dst) {
                        blk_succs.push(dst);
                    }
                }
            }
        }
        if !is_ret && blk_succs.is_empty() {
            blk_bailout = true;
        }
        if is_ret {
            ends_in_return.insert(blk);
        }
        if blk_store {
            has_store.insert(blk);
        }
        if blk_bailout {
            is_bailout.insert(blk);
        }
        succs.insert(blk, blk_succs);
    }

    // Build reverse edges once for fast backward propagation and `no_bailout_after_write` check.
    let mut preds: AHashMap<Block, Vec<Block>> = AHashMap::with_capacity(all_blocks.len());
    for (&blk, blk_succs) in &succs {
        for &s in blk_succs {
            preds.entry(s).or_default().push(blk);
        }
    }

    // Propagate bailout backward: any non-return block whose successors are ALL bailout becomes
    // bailout.
    loop {
        let mut prop_changed = false;
        for &blk in &all_blocks {
            if is_bailout.contains(&blk) || ends_in_return.contains(&blk) {
                continue;
            }
            if succs[&blk].iter().all(|s| is_bailout.contains(s)) {
                is_bailout.insert(blk);
                prop_changed = true;
            }
        }
        if !prop_changed {
            break;
        }
    }
    if is_bailout.contains(&entry_block) {
        return None;
    }

    // Compute which non-bailout blocks can still reach a bailout block (to enforce the strict
    // `no_bailout_after_write` soundness invariant without pruning real writes into no-op-only
    // fast paths).
    let mut can_reach_bailout: AHashSet<Block> = AHashSet::default();
    let mut work: Vec<Block> = Vec::new();
    for &blk in &all_blocks {
        if is_bailout.contains(&blk) {
            continue;
        }
        if succs[&blk].iter().any(|s| is_bailout.contains(s)) && can_reach_bailout.insert(blk) {
            work.push(blk);
        }
    }
    while let Some(blk) = work.pop() {
        if let Some(blk_preds) = preds.get(&blk) {
            for &p in blk_preds {
                if !is_bailout.contains(&p) && can_reach_bailout.insert(p) {
                    work.push(p);
                }
            }
        }
    }

    // Forward 3-color DFS over non-bailout blocks: verify acyclicity, enforce strict
    // `no_bailout_after_write`, collect reachable fast blocks and bailout boundary blocks, and
    // verify return operand types + code size cap.
    let mut color: AHashMap<Block, u8> = AHashMap::default();
    let mut fast_blocks: Vec<Block> = Vec::new();
    let mut bailout_boundary: AHashSet<Block> = AHashSet::default();
    let mut fast_returns = 0usize;
    let mut fast_inst_count = 0usize;
    let mut fast_has_store = false;
    let mut dfs_stack: Vec<(Block, usize)> = vec![(entry_block, 0)];
    color.insert(entry_block, 1);

    while let Some((blk, next_idx)) = dfs_stack.pop() {
        let blk_succs = &succs[&blk];
        if next_idx < blk_succs.len() {
            dfs_stack.push((blk, next_idx + 1));
            let s = blk_succs[next_idx];
            if is_bailout.contains(&s) {
                bailout_boundary.insert(s);
            } else {
                match color.get(&s).copied().unwrap_or(0) {
                    0 => {
                        color.insert(s, 1);
                        dfs_stack.push((s, 0));
                    }
                    1 => return None, // Cycle detected among fast blocks.
                    _ => {}
                }
            }
        } else {
            if has_store.contains(&blk) {
                if can_reach_bailout.contains(&blk) {
                    // Reject rather than pruning writes into a degenerate bail-on-write companion.
                    return None;
                }
                fast_has_store = true;
            }
            color.insert(blk, 2);
            fast_blocks.push(blk);
            fast_inst_count = fast_inst_count.saturating_add(inst_counts[&blk]);
            if fast_inst_count > MAX_FAST_LEAF_INSTS {
                return None;
            }
            if ends_in_return.contains(&blk) {
                fast_returns += 1;
                if matches!(return_kind, FastValueKind::Int | FastValueKind::Object) {
                    let term = func.layout.last_inst(blk)?;
                    let args = func.dfg.inst_args(term);
                    if args.len() != 1 || func.dfg.value_type(args[0]) != types::I32 {
                        return None;
                    }
                }
            }
        }
    }
    if fast_returns == 0 {
        return None;
    }
    // A `void` method that only contains stores inside bailout blocks would produce a degenerate
    // no-op-only fast path that bails out on every real write.
    if return_kind == FastValueKind::Void && !has_store.is_empty() && !fast_has_store {
        return None;
    }

    let mut fast_func = func.clone();
    fast_func.signature.returns.clear();
    match return_kind {
        FastValueKind::Void => {
            fast_func.signature.returns.push(AbiParam::new(types::I32));
        }
        FastValueKind::Int | FastValueKind::Object => {
            fast_func.signature.returns.push(AbiParam::new(types::I64));
        }
        _ => return None,
    }

    {
        let mut cursor = FuncCursor::new(&mut fast_func);
        for &blk in &fast_blocks {
            if !ends_in_return.contains(&blk) {
                continue;
            }
            let term = cursor.func.layout.last_inst(blk)?;
            cursor.goto_inst(term);
            let ret_arg = match return_kind {
                FastValueKind::Void => cursor.ins().iconst(types::I32, 0),
                FastValueKind::Int | FastValueKind::Object => {
                    let ret_val = cursor.func.dfg.inst_args(term)[0];
                    cursor.ins().uextend(types::I64, ret_val)
                }
                _ => return None,
            };
            cursor.func.layout.remove_inst(term);
            cursor.goto_bottom(blk);
            cursor.ins().return_(&[ret_arg]);
        }
        for &bb in &bailout_boundary {
            while let Some(inst) = cursor.func.layout.first_inst(bb) {
                cursor.func.layout.remove_inst(inst);
            }
            cursor.goto_bottom(bb);
            let bail_val = match return_kind {
                FastValueKind::Void => cursor.ins().iconst(types::I32, 1),
                FastValueKind::Int | FastValueKind::Object => cursor.ins().iconst(types::I64, -1),
                _ => return None,
            };
            cursor.ins().return_(&[bail_val]);
            cursor.func.layout.set_cold(bb);
        }
    }

    let mut fast_ctx = codegen::Context::for_function(fast_func);
    fast_ctx.compute_cfg();
    fast_ctx.compute_domtree();
    fast_ctx
        .eliminate_unreachable_code(wasm_target.flags())
        .ok()?;
    fast_ctx.func.sized_stack_slots.clear();
    fast_ctx.func.dfg.resolve_all_aliases();

    if cfg!(debug_assertions)
        && codegen::verify_function(
            &fast_ctx.func,
            CompileTarget::Wasm32(wasm_target).flags_or_isa(),
        )
        .is_err()
    {
        return None;
    }

    Some(fast_ctx)
}

type BuiltWasmModule = (Vec<u8>, Vec<FastValueKind>, FastValueKind, Arc<FastIcTable>);

const MAX_SKIPPED_CALL_DEPTH_CHAIN: u8 = 4;

/// Compiles a root JVM method and (at Tier-2+) any intra-module bundled callees discovered
/// during precount into a single WebAssembly module exporting function `0` as `"f"`.
pub(super) fn build_wasm_module_bytes(
    wasm_target: &Wasm32Target,
    helper_decls: &HelperDecls,
    helper_slots: &AHashMap<&'static str, u32>,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    method_ptr: usize,
    heap: FlatHeapAbi,
    inliner: &dyn InlineProvider,
    enable_exc_tag: bool,
) -> Result<BuiltWasmModule> {
    let emit_opts = WasmEmitOptions {
        enable_exc_tag,
        ..WasmEmitOptions::default()
    };
    let root_has_loop = FastCompiler::has_loop(method);
    let enable_bundling = inliner.is_tier2() && root_has_loop;
    if enable_bundling {
        let (max_funcs, max_total_insns) =
            if inliner.is_mega_specialized() || inliner.has_bundled_mega_callee() {
                (480usize, 112_000usize)
            } else {
                (12usize, 800usize)
            };
        let mut bundle = WasmBundleCollector::new(
            Some((declaring_class_ptr, method_ptr)),
            max_funcs,
            max_total_insns,
        );
        let mut built_root = build_fast_ir(
            CompileTarget::Wasm32(wasm_target),
            helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
            Some(&mut bundle),
            BundleEntryFacts::default(),
        )?;
        if bundle.entries.is_empty() {
            let wasm_bytes = compile_clif_to_wasm(
                &mut built_root.module_ctx,
                wasm_target,
                helper_decls,
                helper_slots,
                emit_opts,
            )?;
            return Ok((
                wasm_bytes,
                built_root.arg_kinds,
                built_root.return_kind,
                built_root.ic_table,
            ));
        }

        let root_cha_valid_ptr = built_root.ic_table.cha_valid_ptr() as usize;
        let mut ctxs: Vec<(codegen::Context, WasmEmitOptions)> =
            Vec::with_capacity(bundle.entries.len() + 1);
        ctxs.push((built_root.module_ctx, emit_opts));
        let mut bundled_ic_tables: Vec<Arc<FastIcTable>> = Vec::with_capacity(bundle.entries.len());
        let mut bundled_class_ptrs: Vec<usize> = Vec::with_capacity(bundle.entries.len());
        let mut bundled_method_ptrs: Vec<usize> = Vec::with_capacity(bundle.entries.len());
        // Inter-procedural call-site facts for private intra-module bundled callees:
        // intersect known-non-null parameter bitmasks, CHA-verified preexisting receiver bitmasks,
        // and verified CHA epochs across every call site targeting each bundled function `1..=N`,
        // rebuilding any already-compiled callee if a later cyclic/back-edge caller weakens its
        // entry assumptions.
        let mut eff_has_caller: Vec<bool> = vec![false; bundle.entries.len()];
        let mut eff_non_null: Vec<u64> = vec![u64::MAX; bundle.entries.len()];
        let mut eff_cha_mask: Vec<u64> = vec![u64::MAX; bundle.entries.len()];
        let mut eff_cha: Vec<bool> = vec![true; bundle.entries.len()];
        let mut eff_depth: Vec<u8> = vec![0; bundle.entries.len()];
        let mut built_non_null: Vec<u64> = Vec::with_capacity(bundle.entries.len());
        let mut built_cha_mask: Vec<u64> = Vec::with_capacity(bundle.entries.len());
        let mut built_cha: Vec<bool> = Vec::with_capacity(bundle.entries.len());
        let mut built_depth: Vec<u8> = Vec::with_capacity(bundle.entries.len());
        let mut built_skip_depth: Vec<bool> = Vec::with_capacity(bundle.entries.len());
        let mut built_is_leaf: Vec<bool> = Vec::with_capacity(bundle.entries.len());
        let mut built_has_loops: Vec<bool> = Vec::with_capacity(bundle.entries.len());
        let mut built_is_sync: Vec<bool> = Vec::with_capacity(bundle.entries.len());
        let mut built_ret_kind: Vec<FastValueKind> = Vec::with_capacity(bundle.entries.len());
        let mut built_call_targets: Vec<Vec<u32>> = Vec::with_capacity(bundle.entries.len());
        let mut rebuild_queue: std::collections::VecDeque<usize> =
            std::collections::VecDeque::new();
        let mut in_rebuild_queue: AHashSet<usize> = AHashSet::default();

        let record_sites = |sites: &[(u32, u64, u64, bool)],
                            caller_edge_depth: u8,
                            built_len: usize,
                            eff_has_caller: &mut Vec<bool>,
                            eff_non_null: &mut Vec<u64>,
                            eff_cha_mask: &mut Vec<u64>,
                            eff_cha: &mut Vec<bool>,
                            eff_depth: &mut Vec<u8>,
                            built_non_null: &[u64],
                            built_cha_mask: &[u64],
                            built_cha: &[bool],
                            built_depth: &[u8],
                            built_skip_depth: &[bool],
                            rebuild_queue: &mut std::collections::VecDeque<usize>,
                            in_rebuild_queue: &mut AHashSet<usize>| {
            for &(target_idx, nn_mask, cha_mask, cha_ok) in sites {
                if target_idx == 0 {
                    continue;
                }
                let slot = (target_idx - 1) as usize;
                if slot >= eff_has_caller.len() {
                    eff_has_caller.resize(slot + 1, false);
                    eff_non_null.resize(slot + 1, u64::MAX);
                    eff_cha_mask.resize(slot + 1, u64::MAX);
                    eff_cha.resize(slot + 1, true);
                    eff_depth.resize(slot + 1, 0);
                }
                eff_has_caller[slot] = true;
                eff_non_null[slot] &= nn_mask;
                eff_cha_mask[slot] &= cha_mask;
                eff_cha[slot] &= cha_ok;
                eff_depth[slot] = eff_depth[slot].max(caller_edge_depth);
                if slot < built_len {
                    let weakened_nn =
                        (built_non_null[slot] & eff_non_null[slot]) != built_non_null[slot];
                    let weakened_cha_mask =
                        (built_cha_mask[slot] & eff_cha_mask[slot]) != built_cha_mask[slot];
                    let weakened_cha = built_cha[slot] && !eff_cha[slot];
                    let weakened_depth =
                        built_skip_depth[slot] && eff_depth[slot] > built_depth[slot];
                    if (weakened_nn || weakened_cha_mask || weakened_cha || weakened_depth)
                        && in_rebuild_queue.insert(slot)
                    {
                        rebuild_queue.push_back(slot);
                    }
                }
            }
        };
        record_sites(
            &built_root.bundled_call_sites,
            1,
            0,
            &mut eff_has_caller,
            &mut eff_non_null,
            &mut eff_cha_mask,
            &mut eff_cha,
            &mut eff_depth,
            &built_non_null,
            &built_cha_mask,
            &built_cha,
            &built_depth,
            &built_skip_depth,
            &mut rebuild_queue,
            &mut in_rebuild_queue,
        );

        let mut bundle_ok = true;
        let mut idx = 0usize;
        while idx < bundle.entries.len() || !rebuild_queue.is_empty() {
            let (slot, is_rebuild) = if idx < bundle.entries.len() {
                let s = idx;
                idx += 1;
                (s, false)
            } else {
                let Some(s) = rebuild_queue.pop_front() else {
                    break;
                };
                in_rebuild_queue.remove(&s);
                (s, true)
            };
            if slot >= eff_has_caller.len() {
                eff_has_caller.resize(slot + 1, false);
                eff_non_null.resize(slot + 1, u64::MAX);
                eff_cha_mask.resize(slot + 1, u64::MAX);
                eff_cha.resize(slot + 1, true);
                eff_depth.resize(slot + 1, 0);
            }
            let (entry_nn, entry_cha_mask, entry_cha, entry_depth, entry_skip_depth) =
                if eff_has_caller[slot] {
                    (
                        eff_non_null[slot],
                        eff_cha_mask[slot],
                        eff_cha[slot],
                        eff_depth[slot],
                        eff_depth[slot] <= MAX_SKIPPED_CALL_DEPTH_CHAIN,
                    )
                } else {
                    (0, 0, false, u8::MAX, false)
                };
            let entry_facts = BundleEntryFacts {
                is_bundled_callee: true,
                non_null_mask: entry_nn,
                cha_verified_mask: entry_cha_mask,
                cha_epoch_verified: entry_cha,
                cha_valid_ptr: Some(root_cha_valid_ptr),
                skip_call_depth_check: entry_skip_depth,
                fast_leaf_map: None,
            };
            let c_ptr = bundle.entries[slot].class_ptr;
            let m_ptr = bundle.entries[slot].method_ptr;
            let mut sub_built: Option<Result<BuiltFastIr>> = None;
            let found = inliner.with_bundled_callee(c_ptr, m_ptr, &mut |sub_cf, sub_method| {
                sub_built = Some(build_fast_ir(
                    CompileTarget::Wasm32(wasm_target),
                    helper_decls,
                    sub_cf,
                    sub_method,
                    c_ptr,
                    m_ptr,
                    heap,
                    inliner,
                    None,
                    Some(&mut bundle),
                    entry_facts,
                ));
            });
            if let (true, Some(Ok(sub))) = (found, sub_built) {
                let sites = sub.bundled_call_sites;
                let mut uniq_targets: Vec<u32> = Vec::new();
                for &(t, _, _, _) in &sites {
                    if t >= 1 && !uniq_targets.contains(&t) {
                        uniq_targets.push(t);
                    }
                }
                let actual_skip_depth = sub.skipped_call_depth;
                let next_edge_depth = if actual_skip_depth {
                    entry_depth.saturating_add(1)
                } else {
                    1
                };
                if is_rebuild {
                    ctxs[slot + 1] = (sub.module_ctx, emit_opts);
                    bundled_ic_tables[slot] = sub.ic_table;
                    built_non_null[slot] = entry_nn;
                    built_cha_mask[slot] = entry_cha_mask;
                    built_cha[slot] = entry_cha;
                    built_depth[slot] = entry_depth;
                    built_skip_depth[slot] = actual_skip_depth;
                    built_is_leaf[slot] = sub.is_leaf_frame;
                    built_has_loops[slot] = sub.has_loops;
                    built_is_sync[slot] = sub.is_synchronized;
                    built_ret_kind[slot] = sub.return_kind;
                    built_call_targets[slot] = uniq_targets;
                } else {
                    ctxs.push((sub.module_ctx, emit_opts));
                    bundled_ic_tables.push(sub.ic_table);
                    bundled_class_ptrs.push(c_ptr);
                    bundled_method_ptrs.push(m_ptr);
                    built_non_null.push(entry_nn);
                    built_cha_mask.push(entry_cha_mask);
                    built_cha.push(entry_cha);
                    built_depth.push(entry_depth);
                    built_skip_depth.push(actual_skip_depth);
                    built_is_leaf.push(sub.is_leaf_frame);
                    built_has_loops.push(sub.has_loops);
                    built_is_sync.push(sub.is_synchronized);
                    built_ret_kind.push(sub.return_kind);
                    built_call_targets.push(uniq_targets);
                }
                record_sites(
                    &sites,
                    next_edge_depth,
                    built_non_null.len(),
                    &mut eff_has_caller,
                    &mut eff_non_null,
                    &mut eff_cha_mask,
                    &mut eff_cha,
                    &mut eff_depth,
                    &built_non_null,
                    &built_cha_mask,
                    &built_cha,
                    &built_depth,
                    &built_skip_depth,
                    &mut rebuild_queue,
                    &mut in_rebuild_queue,
                );
            } else {
                bundle_ok = false;
                break;
            }
        }
        if bundle_ok {
            // Pass 2: seal the bundle so no new indices can be allocated, derive pure fast-leaf
            // companion functions (`H_fast`) for leaf callees called by loop-free non-leaf
            // callers, and rebuild loop-free callers so they call `H_fast` directly with zero
            // shadow-frame prologue/epilogue or pending-exception check on the fast path.
            bundle.seal();
            let mut candidate_set: AHashSet<u32> = AHashSet::default();
            for slot in 0..bundle.entries.len() {
                if !built_is_leaf[slot] && !built_has_loops[slot] {
                    for &t in &built_call_targets[slot] {
                        if (t as usize) <= bundle.entries.len() {
                            candidate_set.insert(t);
                        }
                    }
                }
            }
            let mut candidate_callees: Vec<u32> = candidate_set.into_iter().collect();
            candidate_callees.sort_unstable();
            let mut fast_leaf_map: AHashMap<u32, (u32, FastValueKind)> = AHashMap::default();
            for target_idx in candidate_callees {
                let t_slot = (target_idx - 1) as usize;
                if built_is_leaf[t_slot]
                    && !built_has_loops[t_slot]
                    && !built_is_sync[t_slot]
                    && let Some(fast_ctx) = try_derive_fast_leaf_clif(
                        &ctxs[target_idx as usize].0.func,
                        built_ret_kind[t_slot],
                        wasm_target,
                    )
                {
                    let fast_idx = ctxs.len() as u32;
                    ctxs.push((fast_ctx, emit_opts));
                    fast_leaf_map.insert(target_idx, (fast_idx, built_ret_kind[t_slot]));
                }
            }
            if !fast_leaf_map.is_empty() {
                for slot in 0..bundle.entries.len() {
                    if built_has_loops[slot]
                        || !built_call_targets[slot]
                            .iter()
                            .any(|t| fast_leaf_map.contains_key(t))
                    {
                        continue;
                    }
                    let entry_facts = BundleEntryFacts {
                        is_bundled_callee: true,
                        non_null_mask: built_non_null[slot],
                        cha_verified_mask: built_cha_mask[slot],
                        cha_epoch_verified: built_cha[slot],
                        cha_valid_ptr: Some(root_cha_valid_ptr),
                        skip_call_depth_check: built_skip_depth[slot],
                        fast_leaf_map: Some(&fast_leaf_map),
                    };
                    let c_ptr = bundle.entries[slot].class_ptr;
                    let m_ptr = bundle.entries[slot].method_ptr;
                    let mut sub_built: Option<Result<BuiltFastIr>> = None;
                    let found =
                        inliner.with_bundled_callee(c_ptr, m_ptr, &mut |sub_cf, sub_method| {
                            sub_built = Some(build_fast_ir(
                                CompileTarget::Wasm32(wasm_target),
                                helper_decls,
                                sub_cf,
                                sub_method,
                                c_ptr,
                                m_ptr,
                                heap,
                                inliner,
                                None,
                                Some(&mut bundle),
                                entry_facts,
                            ));
                        });
                    if let (true, Some(Ok(sub))) = (found, sub_built) {
                        ctxs[slot + 1] = (sub.module_ctx, emit_opts);
                        bundled_ic_tables[slot] = sub.ic_table;
                    }
                }
            }
            for entry in bundle.entries {
                if let Some(owner) = entry.owner {
                    built_root.ic_table.retain_owner(owner);
                }
            }
            built_root.ic_table.set_bundled_ic_tables(
                bundled_ic_tables,
                bundled_class_ptrs,
                bundled_method_ptrs,
            );
            let wasm_bytes =
                compile_clif_bundle_to_wasm(&mut ctxs, wasm_target, helper_decls, helper_slots)?;
            return Ok((
                wasm_bytes,
                built_root.arg_kinds,
                built_root.return_kind,
                built_root.ic_table,
            ));
        }
    }

    let mut built = build_fast_ir(
        CompileTarget::Wasm32(wasm_target),
        helper_decls,
        class_file,
        method,
        declaring_class_ptr,
        method_ptr,
        heap,
        inliner,
        None,
        None,
        BundleEntryFacts::default(),
    )?;
    let wasm_bytes = compile_clif_to_wasm(
        &mut built.module_ctx,
        wasm_target,
        helper_decls,
        helper_slots,
        emit_opts,
    )?;
    Ok((
        wasm_bytes,
        built.arg_kinds,
        built.return_kind,
        built.ic_table,
    ))
}
