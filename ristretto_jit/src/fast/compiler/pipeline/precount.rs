//! Pre-lowering IC-site precounting and recursive/speculative inline-tree planning.

use super::super::{
    FastCompiler, GuardedTarget, GuardedTargetBody, IndyPlanEntry, InlineCalleeKind,
    InlinePlanEntry, InlineProvider, PrecountState, ResolvedIndyTarget, WasmBundleCollector,
    call_target_info, classify_intrinsic, inline_instruction_budget, method_inline_key,
};
use super::analysis::{
    BytecodeAnalysis, KnownParamType, analyze_bytecode, analyze_call_arg_types,
    extract_inline_code, extract_partial_early_return_guards, find_this_receiver_call_bcis,
    is_direct_self_call, is_pure_gc_free_nothrow, is_trivial_accessor, return_matches_instruction,
};
use crate::Error::InternalError;
use crate::Result;
use crate::control_flow_graph::InstructionControlFlow;
use crate::fast::abi::InlineFrameEntry;
use crate::fast::wasm_backend::CompileTarget;
use crate::instruction::{CallTarget, call_signature, resolve_field_descriptor};
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassFile, Constant, FieldType, Method, MethodAccessFlags};
use std::any::Any;
use std::sync::Arc;

#[expect(
    clippy::too_many_arguments,
    reason = "speculative precount threads compiler state, inliner, bundle collector, and known receiver tids"
)]
#[expect(
    clippy::too_many_lines,
    reason = "handles two-pass target grouping, bundling, and recursive precount with rollback"
)]
fn precount_speculative_call(
    state: &mut PrecountState,
    isa: CompileTarget<'_>,
    inliner: &dyn InlineProvider,
    bundle: &mut Option<&mut WasmBundleCollector>,
    active_methods: &mut AHashMap<(usize, usize), usize>,
    scope_id: usize,
    bci: usize,
    parent_inline_frame_id: u32,
    depth: usize,
    child_budget: usize,
    declaring_class_ptr: usize,
    kind_code: u32,
    cp_idx: u16,
    caller_has_loops_or_handlers: bool,
    known_recv_tids: Option<&[u32]>,
    call_site_child_params: Option<&AHashMap<usize, KnownParamType>>,
) -> Result<Option<usize>> {
    let is_partial_mega = known_recv_tids.is_none()
        && inliner.is_partial_megamorphic_site(declaring_class_ptr, scope_id, bci);
    if (!state.is_tier2 && !state.is_wasm32) || depth > state.max_inline_depth {
        return Ok(None);
    }
    let max_targets: usize = if is_partial_mega {
        if state.is_wasm32 { 384 } else { 48 }
    } else {
        3
    };
    let spec_size_cap: usize = if is_partial_mega {
        64
    } else if state.is_wasm32 {
        match depth {
            0 => 110,
            1 => 76,
            2 => 56,
            3 => 60,
            _ => 44,
        }
    } else {
        match depth {
            0 => 84,
            1 => 60,
            2 => 44,
            3 => 32,
            _ => 24,
        }
    };
    // Pass 1: group all candidate receiver `type_id`s by concrete `(class, method)` BEFORE
    // recursing into `precount_method` so every inlined target receives its COMPLETE
    // `known_this_tids` set (soundly devirtualizing `this.*` template-method calls).
    let mut tids_by_target: AHashMap<(usize, usize), Vec<u32>> = AHashMap::default();
    let mut group_order: Vec<(usize, usize)> = Vec::new();
    let mut pass1_seen: AHashSet<u32> = AHashSet::default();
    {
        let mut collect_group =
            |expected_tid: u32,
             _callee_cf: &ClassFile<'_>,
             _callee_method: &Method,
             callee_class_ptr: usize,
             callee_method_ptr: usize,
             _owner: Option<Arc<dyn Any + Send + Sync>>| {
                if expected_tid == 0 || !pass1_seen.insert(expected_tid) {
                    return;
                }
                let target_key = (callee_class_ptr, callee_method_ptr);
                if let Some(list) = tids_by_target.get_mut(&target_key) {
                    list.push(expected_tid);
                } else if group_order.len() < max_targets {
                    group_order.push(target_key);
                    tids_by_target.insert(target_key, vec![expected_tid]);
                }
            };
        if let Some(recv_tids) = known_recv_tids {
            let _ = inliner.with_tids_callees(
                declaring_class_ptr,
                kind_code,
                cp_idx,
                recv_tids,
                &mut collect_group,
            );
        } else {
            let _ = inliner.with_speculative_callees(
                declaring_class_ptr,
                scope_id,
                bci,
                kind_code,
                cp_idx,
                &mut collect_group,
            );
        }
    }
    if group_order.is_empty() {
        return Ok(None);
    }

    let cha_dominant_info: Option<((usize, usize), Vec<u32>)> =
        if known_recv_tids.is_none() && !is_partial_mega && state.is_tier2 {
            let candidates: Vec<(usize, usize, usize)> = group_order
                .iter()
                .filter_map(|&k| Some((k.0, k.1, tids_by_target.get(&k)?.len())))
                .collect();
            inliner
                .cha_dominant_target(declaring_class_ptr, kind_code, cp_idx, &candidates)
                .map(|(dom_cls, dom_meth, excluded)| ((dom_cls, dom_meth), excluded))
        } else {
            None
        };
    let cha_dom_key = cha_dominant_info.as_ref().map(|&(k, _)| k);
    let cha_dom_excl_len = cha_dominant_info
        .as_ref()
        .map_or(usize::MAX, |(_, excl)| excl.len());
    let mut cha_dominant_allowed = true;

    let site_saved_state = state.checkpoint();
    let site_first_scope_id = state.next_scope_id;
    let site_saved_bundle = bundle.as_deref().map(WasmBundleCollector::checkpoint);
    let primary_key = group_order[0];
    let mut guarded_targets: Vec<GuardedTarget> = Vec::with_capacity(group_order.len());
    let mut target_by_method: AHashMap<(usize, usize), usize> = AHashMap::default();
    let mut spec_max_shadow: Option<usize> = None;
    let mut spec_err: Option<crate::Error> = None;
    let mut kept_primary = false;
    let mut kept_non_trivial = false;
    let mut dropped_non_trivial = false;
    let mut attempt_spec = |_expected_tid: u32,
                            callee_cf: &ClassFile<'_>,
                            callee_method: &Method,
                            callee_class_ptr: usize,
                            callee_method_ptr: usize,
                            owner: Option<Arc<dyn Any + Send + Sync>>| {
        if spec_err.is_some() {
            return;
        }
        let target_key = (callee_class_ptr, callee_method_ptr);
        if target_by_method.contains_key(&target_key) {
            return;
        }
        let Some(group_tids) = tids_by_target.get(&target_key) else {
            return;
        };
        if guarded_targets.len() >= max_targets {
            return;
        }
        let callee_key = method_inline_key(callee_class_ptr, callee_method);
        let callee_is_sync = callee_method
            .access_flags
            .contains(MethodAccessFlags::SYNCHRONIZED);
        let is_sync_static = callee_is_sync
            && callee_method
                .access_flags
                .contains(MethodAccessFlags::STATIC);
        if is_sync_static || !FastCompiler::can_compile(callee_cf, callee_method) {
            return;
        }
        let Some((callee_code, callee_exc_table)) = extract_inline_code(callee_method) else {
            return;
        };
        let callee_analysis = analyze_bytecode(
            callee_code,
            callee_exc_table,
            callee_class_ptr,
            inliner,
            true,
        );
        let callee_has_loop = callee_code.iter().enumerate().any(|(i, ins)| {
            callee_analysis.reachable[i]
                && ins.branch_offsets().any(|off| off <= 0)
                && callee_analysis.folded_branch[i] != Some(false)
        });
        let callee_live_insns = callee_analysis.live_insns;
        let allow_stabilized_loop_bundle = callee_has_loop
            && !state.is_bundled_callee
            && state.root_has_loop
            && inliner.is_stabilized_loop_callee(callee_class_ptr, callee_method_ptr);
        let can_bundle = state.is_wasm32
            && state.is_tier2
            && (!callee_has_loop || allow_stabilized_loop_bundle)
            && callee_analysis.has_reachable_return
            && callee_live_insns <= 512;
        let pure_gc_free_nothrow = can_bundle
            && is_pure_gc_free_nothrow(
                callee_cf,
                callee_method,
                callee_class_ptr,
                callee_code,
                callee_exc_table,
                &callee_analysis,
                callee_has_loop,
                inliner,
            );
        let try_bundle = |bundle: &mut Option<&mut WasmBundleCollector>,
                          guarded_targets: &mut Vec<GuardedTarget>,
                          target_by_method: &mut AHashMap<(usize, usize), usize>,
                          owner: Option<Arc<dyn Any + Send + Sync>>|
         -> bool {
            if !can_bundle {
                return false;
            }
            if let Some(collector) = bundle.as_deref_mut()
                && let Some(wasm_func_idx) = collector.register(
                    callee_class_ptr,
                    callee_method_ptr,
                    callee_live_insns,
                    owner,
                )
            {
                let idx = guarded_targets.len();
                guarded_targets.push(GuardedTarget {
                    expected_type_ids: group_tids.clone(),
                    body: GuardedTargetBody::BundledCall {
                        wasm_func_idx,
                        pure_gc_free_nothrow,
                    },
                });
                target_by_method.insert(target_key, idx);
                return true;
            }
            false
        };
        let has_monitor_ops = callee_code
            .iter()
            .any(|i| matches!(i, Instruction::Monitorenter | Instruction::Monitorexit));
        if active_methods.get(&callee_key).copied().unwrap_or(0) > 0
            || (state.has_monitors && callee_is_sync)
            || (state.is_wasm32 && callee_is_sync && bundle.is_some())
            || has_monitor_ops
        {
            if try_bundle(bundle, &mut guarded_targets, &mut target_by_method, owner) {
                if target_key == primary_key {
                    kept_primary = true;
                }
                kept_non_trivial = true;
            } else {
                dropped_non_trivial = true;
            }
            return;
        }
        if state.is_wasm32 && !state.is_tier2 && !callee_exc_table.is_empty() {
            dropped_non_trivial = true;
            return;
        }
        // Inside partial-megamorphic dispatch loops on `wasm32`, or inside bundled callees when
        // the target is non-trivial/call-heavy/looping, share exception-handling helpers
        // (`try/catch` blocks) once as an intra-module `call $helper` instead of duplicating their
        // cold catch handlers. Compact loop-free `try/catch` accessors (<= 2 hot calls, e.g.
        // `super.set*` + hook) still inline directly into bundled callees so hot memory/TLB
        // helpers stay true `is_leaf_frame` leaves with zero shadow-frame prologue/epilogue.
        let callee_hot_calls = callee_code
            .iter()
            .enumerate()
            .filter(|&(i, ins)| {
                callee_analysis.reachable[i]
                    && callee_analysis.is_hot[i]
                    && matches!(
                        ins,
                        Instruction::Invokevirtual(_)
                            | Instruction::Invokespecial(_)
                            | Instruction::Invokestatic(_)
                            | Instruction::Invokeinterface(_, _)
                            | Instruction::Invokedynamic(_)
                    )
            })
            .count();
        if (state.in_partial_mega
            || (state.is_bundled_callee
                && (callee_analysis.hot_insns > 64 || callee_hot_calls > 2 || callee_has_loop)))
            && !callee_exc_table.is_empty()
            && can_bundle
            && try_bundle(
                bundle,
                &mut guarded_targets,
                &mut target_by_method,
                owner.clone(),
            )
        {
            if target_key == primary_key {
                kept_primary = true;
            }
            kept_non_trivial = true;
            return;
        }
        // Never inline a non-trivial loop containing exception handlers into an outer method that
        // already has loops or exception handlers, or on `wasm32` (where the inner dispatch loop
        // should stay independent to reach Tier-3/Tier-4 and then bundle cleanly once as an
        // intra-module helper rather than duplicating across multiple guarded branches). On
        // native, match direct-call nested-loop gating by keeping non-trivial (`>= 20` hot insns)
        // looping callees out-of-line inside looping callers unless they are compact higher-order
        // loops taking a known exact lambda argument (`hot_insns < 32`).
        let spec_has_exact_arg = call_site_child_params.is_some_and(|params| {
            params
                .iter()
                .any(|(&slot, t)| slot >= 1 && matches!(t, KnownParamType::Exact(_)))
        });
        let spec_allow_higher_order_loop = !state.is_wasm32
            && state.is_tier2
            && spec_has_exact_arg
            && callee_exc_table.is_empty()
            && callee_analysis.hot_insns < 32;
        let spec_disallow_nested_loop = !is_partial_mega
            && callee_has_loop
            && ((!callee_exc_table.is_empty()
                && (caller_has_loops_or_handlers || state.is_wasm32))
                || (!state.is_wasm32
                    && caller_has_loops_or_handlers
                    && !spec_allow_higher_order_loop
                    && callee_analysis.hot_insns >= 20));
        if spec_disallow_nested_loop {
            if try_bundle(bundle, &mut guarded_targets, &mut target_by_method, owner) {
                if target_key == primary_key {
                    kept_primary = true;
                }
                kept_non_trivial = true;
            } else {
                dropped_non_trivial = true;
            }
            return;
        }
        let trivial = is_trivial_accessor(callee_code, callee_exc_table, &callee_analysis);
        let size_limit = if is_partial_mega {
            spec_size_cap
        } else {
            inline_instruction_budget(depth, state.wide_inline_budget, state.is_wasm32)
                .min(spec_size_cap)
        };
        let insn_charge = if trivial {
            1
        } else {
            callee_analysis.hot_insns
        };
        let callee_is_zero_hot_call_leaf =
            callee_hot_calls == 0 && !callee_has_loop && callee_analysis.hot_insns <= 64;
        let callee_keeps_bundled_leaf = state.is_wasm32
            && state.is_bundled_callee
            && !state.root_has_loop
            && !callee_has_loop
            && callee_analysis.hot_insns <= 64
            && (callee_hot_calls == 0 || (callee_hot_calls <= 2 && state.hot_call_count == 0));
        let total_cap = if trivial {
            state.max_total_inline_instructions + 256
        } else if callee_keeps_bundled_leaf {
            state.max_total_inline_instructions + 192
        } else if is_partial_mega {
            state.max_total_inline_instructions.saturating_sub(192)
        } else {
            state.max_total_inline_instructions
        };
        let max_live_insns = if state.is_wasm32 && !state.is_tier2 {
            64
        } else {
            320
        };
        let callee_is_tiny_leaf =
            (callee_analysis.hot_insns <= 24 && callee_exc_table.is_empty() && !callee_has_loop)
                || callee_is_zero_hot_call_leaf
                || callee_keeps_bundled_leaf;
        let bundled_call_cap = if depth == 0 { 64 } else { 40 };
        if !callee_analysis.has_reachable_return
            || callee_analysis.live_insns > max_live_insns
            || (!trivial && callee_analysis.hot_insns > size_limit)
            || state.total_inlined_instructions + insn_charge > total_cap
            || (!trivial
                && !callee_is_tiny_leaf
                && state.is_wasm32
                && state.is_bundled_callee
                && !state.root_has_loop
                && (state.hot_call_count >= 4 || state.call_count >= bundled_call_cap)
                && can_bundle)
        {
            if try_bundle(bundle, &mut guarded_targets, &mut target_by_method, owner) {
                if target_key == primary_key {
                    kept_primary = true;
                }
                if !trivial {
                    kept_non_trivial = true;
                }
            } else if !trivial {
                dropped_non_trivial = true;
            }
            return;
        }
        let child_scope_id = state.next_scope_id;
        state.next_scope_id += 1;
        let saved_state = state.checkpoint();
        let saved_bundle = bundle.as_deref().map(WasmBundleCollector::checkpoint);
        let child_inline_frame_id = (saved_state.inline_frames_len + 1) as u32;
        state.inline_frames.push(InlineFrameEntry {
            parent: parent_inline_frame_id,
            caller_bci: bci as u32,
            class_ptr: callee_class_ptr,
            method_ptr: callee_method_ptr,
        });
        state.total_inlined_instructions += insn_charge;
        *active_methods.entry(callee_key).or_insert(0) += 1;
        // For Top-K partial megamorphic inlining, give each inlined case 2 levels of compact
        // single-call helper inlining (e.g. `Processor.zf() -> getZeroFlag`) while preventing
        // multi-call wrappers from expanding inside the N-way `br_table`.
        let child_depth = if is_partial_mega {
            if state.is_wasm32 {
                state.max_inline_depth.saturating_sub(2).max(depth + 1)
            } else {
                state.max_inline_depth.max(depth + 1)
            }
        } else {
            depth + 1
        };
        let saved_in_partial_mega = state.in_partial_mega;
        if is_partial_mega {
            state.in_partial_mega = true;
        }
        let child_known_this_tids = if cha_dom_key == Some(target_key) {
            let dom_has_this_calls = !find_this_receiver_call_bcis(
                &callee_cf.constant_pool,
                callee_method,
                callee_code,
                callee_exc_table,
            )
            .is_empty();
            // Keep concrete `known_this_tids` when inlining a template method containing
            // nested `this.*` calls (e.g. `translateAddressRead -> this.checkAddress`) or
            // when the negative guard would need >2 excluded checks, so nested `this.*`
            // dispatches stay `fully_covered` with zero `miss_block` regressions.
            (dom_has_this_calls || cha_dom_excl_len > 2).then(|| {
                cha_dominant_allowed = false;
                group_tids.as_slice()
            })
        } else {
            Some(group_tids.as_slice())
        };
        let mut child_param_types = call_site_child_params.cloned().unwrap_or_default();
        if let Some(tids) = child_known_this_tids {
            child_param_types.insert(0, KnownParamType::Speculative(tids.to_vec()));
        } else {
            child_param_types.remove(&0);
        }
        let res = precount_method(
            state,
            isa,
            inliner,
            bundle,
            active_methods,
            child_scope_id,
            child_inline_frame_id,
            child_depth,
            child_budget,
            callee_cf,
            callee_method,
            callee_class_ptr,
            callee_method_ptr,
            false,
            false,
            Some(callee_analysis),
            &child_param_types,
        );
        state.in_partial_mega = saved_in_partial_mega;
        if let Some(cnt) = active_methods.get_mut(&callee_key) {
            *cnt -= 1;
            if *cnt == 0 {
                active_methods.remove(&callee_key);
            }
        }
        let extra_sync_roots = if callee_method
            .access_flags
            .contains(MethodAccessFlags::SYNCHRONIZED)
        {
            2usize
        } else {
            0usize
        };
        // On `wasm32`, keep partial-megamorphic dispatch loops compact and L1i-resident by
        // allowing only the hottest low-call-count arms to inline while bundling heavier/colder
        // calling arms into direct 1-cycle intra-module `call $N` helpers. Inside depth-0
        // loop-free bundled wrappers (e.g. `Segment.getDoubleWord -> LinearAddressSpace`), allow
        // inlining zero-hot-call callees whose `CallIc`s live strictly in cold `catch` handlers
        // so the wrapper collapses into a zero-shadow-frame leaf function.
        let bundled_low_hot_calls = (depth <= 2
            && state.hot_call_count == saved_state.hot_call_count)
            || (depth == 0 && saved_state.hot_call_count == 0 && state.hot_call_count <= 2);
        let max_low_hot_cold_calls = if depth == 0 { 48 } else { 16 };
        let reject_for_wasm_call_ic = state.is_wasm32
            && can_bundle
            && ((is_partial_mega && state.call_count > saved_state.call_count)
                || (state.is_bundled_callee
                    && !state.root_has_loop
                    && if bundled_low_hot_calls {
                        state.call_count > saved_state.call_count + max_low_hot_cold_calls
                    } else {
                        state.call_count > saved_state.call_count + 8
                    }));
        match res {
            Ok(child_shadow)
                if !reject_for_wasm_call_ic
                    && child_shadow.saturating_add(extra_sync_roots) <= child_budget =>
            {
                let idx = guarded_targets.len();
                guarded_targets.push(GuardedTarget {
                    expected_type_ids: group_tids.clone(),
                    body: GuardedTargetBody::Inline {
                        child_scope_id,
                        child_inline_frame_id,
                    },
                });
                target_by_method.insert(target_key, idx);
                if target_key == primary_key {
                    kept_primary = true;
                }
                if !trivial {
                    kept_non_trivial = true;
                }
                if let Some(o) = owner {
                    state.retained_owners.push(o);
                }
                let total_s = child_shadow.saturating_add(extra_sync_roots);
                spec_max_shadow = Some(spec_max_shadow.map_or(total_s, |prev| prev.max(total_s)));
            }
            Ok(_) => {
                state.rollback(&saved_state, child_scope_id);
                if let (Some(collector), Some(bcp)) = (bundle.as_deref_mut(), saved_bundle) {
                    collector.rollback(bcp);
                }
                if try_bundle(bundle, &mut guarded_targets, &mut target_by_method, owner) {
                    if target_key == primary_key {
                        kept_primary = true;
                    }
                    if !trivial {
                        kept_non_trivial = true;
                    }
                } else if !trivial {
                    dropped_non_trivial = true;
                }
            }
            Err(err) => {
                state.rollback(&saved_state, child_scope_id);
                if let (Some(collector), Some(bcp)) = (bundle.as_deref_mut(), saved_bundle) {
                    collector.rollback(bcp);
                }
                spec_err = Some(err);
            }
        }
    };
    if let Some(recv_tids) = known_recv_tids {
        let _ = inliner.with_tids_callees(
            declaring_class_ptr,
            kind_code,
            cp_idx,
            recv_tids,
            &mut attempt_spec,
        );
    } else {
        let _ = inliner.with_speculative_callees(
            declaring_class_ptr,
            scope_id,
            bci,
            kind_code,
            cp_idx,
            &mut attempt_spec,
        );
    }
    if let Some(err) = spec_err {
        state.rollback(&site_saved_state, site_first_scope_id);
        if let (Some(collector), Some(bcp)) = (bundle.as_deref_mut(), site_saved_bundle) {
            collector.rollback(bcp);
        }
        return Err(err);
    }
    if !is_partial_mega
        && dropped_non_trivial
        && (!kept_non_trivial || (bundle.is_none() && !kept_primary))
    {
        // Never emit a guarded inline that ONLY covers trivial cold stubs (e.g. `return 0;` /
        // empty no-op implementations) after every non-trivial observed implementation failed
        // inlining/bundling, or in a loop-free method (`bundle.is_none()`) where the primary
        // caller-local observed target (`group_order[0]`) failed to inline while only cold
        // secondary targets succeeded: either would force the real hot target into the slow cold
        // `miss_block` on every invocation. Roll back and let the normal CallIc dispatch cleanly.
        state.rollback(&site_saved_state, site_first_scope_id);
        if let (Some(collector), Some(bcp)) = (bundle.as_deref_mut(), site_saved_bundle) {
            collector.rollback(bcp);
        }
        return Ok(None);
    }
    if !guarded_targets.is_empty() {
        let cha_dominant = if cha_dominant_allowed {
            cha_dominant_info.and_then(|(dom_key, excluded_tids)| {
                let &dom_idx = target_by_method.get(&dom_key)?;
                Some((dom_idx, excluded_tids))
            })
        } else {
            None
        };
        state.inline_plan.insert(
            (scope_id, bci),
            InlinePlanEntry::Guarded {
                targets: guarded_targets,
                cha_dominant,
            },
        );
    }
    Ok(spec_max_shadow)
}

#[expect(
    clippy::too_many_arguments,
    reason = "precount threads compiler state, inliner, bundle collector, and known_this_tids"
)]
pub(super) fn precount_method(
    state: &mut PrecountState,
    isa: CompileTarget<'_>,
    inliner: &dyn InlineProvider,
    bundle: &mut Option<&mut WasmBundleCollector>,
    active_methods: &mut AHashMap<(usize, usize), usize>,
    scope_id: usize,
    parent_inline_frame_id: u32,
    depth: usize,
    remaining_shadow_budget: usize,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    declaring_method_ptr: usize,
    allow_tce: bool,
    parent_in_entry_block: bool,
    precomputed_analysis: Option<BytecodeAnalysis>,
    known_param_types: &AHashMap<usize, KnownParamType>,
) -> Result<usize> {
    let Some((max_stack, max_locals, instructions, exception_table)) =
        method.attributes.iter().find_map(|attr| {
            if let Attribute::Code {
                max_stack,
                max_locals,
                code,
                exception_table,
                ..
            } = attr
            {
                Some((*max_stack, *max_locals, code, exception_table))
            } else {
                None
            }
        })
    else {
        return Err(InternalError("No Code attribute found".to_owned()));
    };

    let analysis = precomputed_analysis.unwrap_or_else(|| {
        analyze_bytecode(
            instructions,
            exception_table,
            declaring_class_ptr,
            inliner,
            allow_tce || scope_id > 0,
        )
    });

    let constant_pool = &class_file.constant_pool;
    let method_name_str = constant_pool
        .try_get_utf8(method.name_index)
        .ok()
        .map(|s| s.to_str_lossy());
    let method_kind_flags: i32 = match method_name_str.as_deref() {
        Some("<init>") => 1 << 30,
        Some("<clinit>") => 1 << 29,
        _ => 0,
    };
    let is_sync = method
        .access_flags
        .contains(MethodAccessFlags::SYNCHRONIZED);
    if is_sync {
        state.has_monitors = true;
        if scope_id > 0 {
            state.has_non_root_monitors = true;
        }
    }
    if !exception_table.is_empty() {
        state.has_exception_handlers = true;
    }
    let root_ret_type = if allow_tce
        && scope_id == 0
        && !is_sync
        && exception_table.is_empty()
        && !instructions.iter().enumerate().any(|(i, ins)| {
            analysis.reachable[i]
                && matches!(
                    ins,
                    Instruction::Monitorenter | Instruction::Monitorexit | Instruction::Athrow
                )
        }) {
        constant_pool
            .try_get_utf8(method.descriptor_index)
            .ok()
            .and_then(|d| FieldType::parse_method_descriptor(d).ok())
            .map(|(_, ret)| ret)
    } else {
        None
    };
    let caller_has_loops_or_handlers = !exception_table.is_empty()
        || instructions.iter().enumerate().any(|(i, ins)| {
            analysis.reachable[i]
                && ins.branch_offsets().any(|off| off <= 0)
                && analysis.folded_branch[i] != Some(false)
        });
    let mut repeated_call_counts: AHashMap<u16, u8> = AHashMap::default();
    if depth >= 1 {
        for (ins_idx, ins) in instructions.iter().enumerate() {
            if analysis.is_hot[ins_idx]
                && let Some(t) = CallTarget::from_instruction(ins)
            {
                let (cp_idx, _, _) = call_target_info(t);
                let cnt = repeated_call_counts.entry(cp_idx).or_insert(0);
                *cnt = cnt.saturating_add(1);
            }
        }
    }
    let call_arg_types = analyze_call_arg_types(
        constant_pool,
        method,
        declaring_class_ptr,
        declaring_method_ptr,
        instructions,
        exception_table,
        inliner,
        known_param_types,
    );
    let base_self_roots = usize::from(max_locals) + usize::from(max_stack);
    let mut self_max_call_args = 0usize;
    let mut max_child_shadow = 0usize;
    let mut in_entry_block = parent_in_entry_block;

    for (ins_idx, (bci, ins)) in Instruction::with_offsets(instructions).enumerate() {
        if !analysis.reachable[ins_idx] {
            continue;
        }
        let is_hot = analysis.is_hot[ins_idx];
        if ins.branch_offsets().any(|offset| offset <= 0)
            && analysis.folded_branch[ins_idx] != Some(false)
        {
            state.has_loops = true;
            if !state.is_wasm32 && state.is_tier2 && state.wide_inline_budget {
                state.max_inline_depth = state.max_inline_depth.max(6);
                state.max_total_inline_instructions = state.max_total_inline_instructions.max(1024);
            }
        }
        if ins.changes_control_flow() && analysis.folded_branch[ins_idx].is_none() {
            in_entry_block = false;
        }
        match ins {
            Instruction::New(_) | Instruction::Anewarray(_) => {
                state.alloc_count += 1;
                state.has_allocs = true;
                if is_hot {
                    state.has_hot_allocs = true;
                }
            }
            Instruction::Newarray(_) => {
                state.has_allocs = true;
                if is_hot {
                    state.has_hot_allocs = true;
                }
            }
            Instruction::Getfield(idx) => {
                state.field_count += 1;
                if inliner
                    .resolve_instance_field(declaring_class_ptr, *idx)
                    .is_none()
                {
                    state.has_unfolded_ic_slow = true;
                    if is_hot {
                        state.has_hot_unfolded_ic_slow = true;
                    }
                }
            }
            Instruction::Putfield(idx) => {
                state.field_count += 1;
                if resolve_field_descriptor(constant_pool, *idx)
                    .is_ok_and(|d| matches!(d.as_bytes().first(), Some(b'L' | b'[')))
                {
                    state.has_ref_stores = true;
                    if is_hot {
                        state.has_hot_ref_stores = true;
                    }
                }
                let folded = inliner
                    .resolve_instance_field(declaring_class_ptr, *idx)
                    .is_some_and(|r| {
                        !r.is_final
                            || (method_kind_flags == (1 << 30)
                                && declaring_class_ptr == r.declaring_class_ptr)
                    });
                if !folded {
                    state.has_unfolded_ic_slow = true;
                    if is_hot {
                        state.has_hot_unfolded_ic_slow = true;
                    }
                }
            }
            Instruction::Getstatic(idx) => {
                state.static_count += 1;
                if inliner
                    .resolve_static_field(declaring_class_ptr, *idx)
                    .is_none()
                {
                    state.has_unfolded_ic_slow = true;
                    if is_hot {
                        state.has_hot_unfolded_ic_slow = true;
                    }
                }
            }
            Instruction::Putstatic(idx) => {
                state.static_count += 1;
                let is_ref = resolve_field_descriptor(constant_pool, *idx)
                    .is_ok_and(|d| matches!(d.as_bytes().first(), Some(b'L' | b'[')));
                if is_ref {
                    state.has_ref_stores = true;
                    state.has_unfolded_ic_slow = true;
                    if is_hot {
                        state.has_hot_ref_stores = true;
                        state.has_hot_unfolded_ic_slow = true;
                    }
                } else {
                    let folded = inliner
                        .resolve_static_field(declaring_class_ptr, *idx)
                        .is_some_and(|r| {
                            !r.is_final
                                || (method_kind_flags == (1 << 29)
                                    && declaring_class_ptr == r.declaring_class_ptr)
                        });
                    if !folded {
                        state.has_unfolded_ic_slow = true;
                        if is_hot {
                            state.has_hot_unfolded_ic_slow = true;
                        }
                    }
                }
            }
            Instruction::Checkcast(_) | Instruction::Instanceof(_) => {
                state.type_check_count += 1;
                if is_hot {
                    state.hot_type_check_count += 1;
                }
            }
            Instruction::Aastore => {
                state.aastore_count += 1;
                state.has_ref_stores = true;
                if is_hot {
                    state.hot_aastore_count += 1;
                    state.has_hot_ref_stores = true;
                }
            }
            Instruction::Monitorenter | Instruction::Monitorexit => {
                state.has_monitors = true;
                state.has_non_root_monitors = true;
            }
            Instruction::Ldc(idx) => {
                if !matches!(
                    constant_pool.try_get(u16::from(*idx))?,
                    Constant::Integer(_)
                        | Constant::Float(_)
                        | Constant::Long(_)
                        | Constant::Double(_)
                ) && inliner
                    .resolve_const_object(declaring_class_ptr, u16::from(*idx))
                    .is_none()
                {
                    state.ldc_count += 1;
                    if is_hot {
                        state.hot_ldc_count += 1;
                    }
                }
            }
            Instruction::Ldc_w(idx) => {
                if !matches!(
                    constant_pool.try_get(*idx)?,
                    Constant::Integer(_)
                        | Constant::Float(_)
                        | Constant::Long(_)
                        | Constant::Double(_)
                ) && inliner
                    .resolve_const_object(declaring_class_ptr, *idx)
                    .is_none()
                {
                    state.ldc_count += 1;
                    if is_hot {
                        state.hot_ldc_count += 1;
                    }
                }
            }
            Instruction::Multianewarray(_, dims) => {
                state.has_allocs = true;
                if is_hot {
                    state.has_hot_allocs = true;
                }
                let d = usize::from(*dims);
                self_max_call_args = self_max_call_args.max(d);
                state.max_call_args = state.max_call_args.max(d);
            }
            Instruction::Invokedynamic(cp_idx) => {
                if state.is_tier2
                    && is_hot
                    && depth < state.max_inline_depth + 2
                    && let Some(resolved_indy) =
                        inliner.resolve_indy_site(declaring_class_ptr, declaring_method_ptr, bci)
                {
                    match resolved_indy {
                        ResolvedIndyTarget::ConstantObject {
                            type_id,
                            encoded_ptr,
                            owner,
                        } => {
                            state.indy_plan.insert(
                                (scope_id, bci),
                                IndyPlanEntry::ConstantObject {
                                    type_id,
                                    encoded_ptr,
                                },
                            );
                            if let Some(o) = owner {
                                state.retained_owners.push(o);
                            }
                            continue;
                        }
                        ResolvedIndyTarget::Construct {
                            alloc_info,
                            ctor_class_ptr,
                            ctor_method_ptr,
                            owner,
                        } if alloc_info.is_initialized
                            && !alloc_info.is_finalizable
                            && !alloc_info.is_reference_subclass
                            && alloc_info.type_id != 0
                            && let Some(child_budget) = remaining_shadow_budget
                                .checked_sub(base_self_roots + self_max_call_args)
                            && child_budget > 0 =>
                        {
                            let mut ctor_res: Result<Option<usize>> = Ok(None);
                            let mut try_ctor = |ctor_cf: &ClassFile<'_>,
                                                ctor_method: &Method,
                                                c_class_ptr: usize,
                                                c_method_ptr: usize,
                                                _kind: InlineCalleeKind,
                                                ctor_owner: Option<Arc<dyn Any + Send + Sync>>| {
                                let ctor_key = method_inline_key(c_class_ptr, ctor_method);
                                if active_methods.get(&ctor_key).copied().unwrap_or(0) > 0
                                    || ctor_method
                                        .access_flags
                                        .contains(MethodAccessFlags::SYNCHRONIZED)
                                    || !FastCompiler::can_compile(ctor_cf, ctor_method)
                                {
                                    return;
                                }
                                let Some((ctor_code, ctor_exc)) = extract_inline_code(ctor_method)
                                else {
                                    return;
                                };
                                if !ctor_exc.is_empty() {
                                    return;
                                }
                                let ctor_analysis = analyze_bytecode(
                                    ctor_code,
                                    ctor_exc,
                                    c_class_ptr,
                                    inliner,
                                    true,
                                );
                                let ctor_has_loop = ctor_code.iter().enumerate().any(|(i, ci)| {
                                    ctor_analysis.reachable[i]
                                        && ci.branch_offsets().any(|off| off <= 0)
                                        && ctor_analysis.folded_branch[i] != Some(false)
                                });
                                if ctor_has_loop
                                    || !ctor_analysis.has_reachable_return
                                    || ctor_analysis.hot_insns > 48
                                {
                                    return;
                                }
                                let child_scope_id = state.next_scope_id;
                                state.next_scope_id += 1;
                                let saved_cp = state.checkpoint();
                                let child_inline_frame_id = (saved_cp.inline_frames_len + 1) as u32;
                                state.inline_frames.push(InlineFrameEntry {
                                    parent: parent_inline_frame_id,
                                    caller_bci: bci as u32,
                                    class_ptr: c_class_ptr,
                                    method_ptr: c_method_ptr,
                                });
                                let ctor_charge = ctor_analysis.hot_insns.max(1);
                                state.total_inlined_instructions += ctor_charge;
                                *active_methods.entry(ctor_key).or_insert(0) += 1;
                                let empty_params = AHashMap::default();
                                let r = precount_method(
                                    state,
                                    isa,
                                    inliner,
                                    bundle,
                                    active_methods,
                                    child_scope_id,
                                    child_inline_frame_id,
                                    depth + 1,
                                    child_budget,
                                    ctor_cf,
                                    ctor_method,
                                    c_class_ptr,
                                    c_method_ptr,
                                    false,
                                    in_entry_block,
                                    Some(ctor_analysis),
                                    &empty_params,
                                );
                                if let Some(cnt) = active_methods.get_mut(&ctor_key) {
                                    *cnt -= 1;
                                    if *cnt == 0 {
                                        active_methods.remove(&ctor_key);
                                    }
                                }
                                match r {
                                    Ok(child_shadow) if child_shadow <= child_budget => {
                                        state.indy_plan.insert(
                                            (scope_id, bci),
                                            IndyPlanEntry::Construct {
                                                alloc_info: alloc_info.clone(),
                                                ctor_class_ptr: c_class_ptr,
                                                ctor_method_ptr: c_method_ptr,
                                                child_scope_id,
                                                child_inline_frame_id,
                                            },
                                        );
                                        if let Some(o) = &alloc_info.owner {
                                            state.retained_owners.push(Arc::clone(o));
                                        }
                                        if let Some(o) = &owner {
                                            state.retained_owners.push(Arc::clone(o));
                                        }
                                        if let Some(o) = ctor_owner {
                                            state.retained_owners.push(o);
                                        }
                                        ctor_res = Ok(Some(child_shadow));
                                    }
                                    Ok(_) => {
                                        state.rollback(&saved_cp, child_scope_id);
                                    }
                                    Err(err) => {
                                        state.rollback(&saved_cp, child_scope_id);
                                        ctor_res = Err(err);
                                    }
                                }
                            };
                            let _ = inliner.with_indy_ctor(
                                ctor_class_ptr,
                                ctor_method_ptr,
                                &mut try_ctor,
                            );
                            if let Some(child_shadow) = ctor_res? {
                                max_child_shadow = max_child_shadow.max(child_shadow);
                                state.has_allocs = true;
                                state.has_hot_allocs = true;
                                continue;
                            }
                        }
                        ResolvedIndyTarget::DirectCall {
                            target_class_ptr,
                            target_method_ptr,
                            has_receiver_null_check,
                            owner,
                        } if !(state.is_wasm32 && inliner.is_synthetic_thunk(target_class_ptr))
                            && let Some(child_budget) = remaining_shadow_budget
                                .checked_sub(base_self_roots + self_max_call_args)
                            && child_budget > 0 =>
                        {
                            let mut direct_res: Result<Option<usize>> = Ok(None);
                            let mut try_direct = |callee_cf: &ClassFile<'_>,
                                                  callee_method: &Method,
                                                  c_class_ptr: usize,
                                                  c_method_ptr: usize,
                                                  _kind: InlineCalleeKind,
                                                  callee_owner: Option<
                                Arc<dyn Any + Send + Sync>,
                            >| {
                                let callee_key = method_inline_key(c_class_ptr, callee_method);
                                if active_methods.get(&callee_key).copied().unwrap_or(0) > 0
                                    || callee_method
                                        .access_flags
                                        .contains(MethodAccessFlags::SYNCHRONIZED)
                                    || !FastCompiler::can_compile(callee_cf, callee_method)
                                {
                                    return;
                                }
                                let Some((callee_code, callee_exc)) =
                                    extract_inline_code(callee_method)
                                else {
                                    return;
                                };
                                if !callee_exc.is_empty() {
                                    return;
                                }
                                let callee_analysis = analyze_bytecode(
                                    callee_code,
                                    callee_exc,
                                    c_class_ptr,
                                    inliner,
                                    true,
                                );
                                let callee_has_loop =
                                    callee_code.iter().enumerate().any(|(i, ci)| {
                                        callee_analysis.reachable[i]
                                            && ci.branch_offsets().any(|off| off <= 0)
                                            && callee_analysis.folded_branch[i] != Some(false)
                                    });
                                let has_monitors = callee_code.iter().any(|ci| {
                                    matches!(
                                        ci,
                                        Instruction::Monitorenter | Instruction::Monitorexit
                                    )
                                });
                                let charge = callee_analysis.hot_insns.max(1);
                                if callee_has_loop
                                    || has_monitors
                                    || !callee_analysis.has_reachable_return
                                    || callee_analysis.hot_insns > 160
                                    || callee_analysis.live_insns > 320
                                    || state.total_inlined_instructions + charge
                                        > state.max_total_inline_instructions + 160
                                {
                                    return;
                                }
                                let child_scope_id = state.next_scope_id;
                                state.next_scope_id += 1;
                                let saved_cp = state.checkpoint();
                                let child_inline_frame_id = (saved_cp.inline_frames_len + 1) as u32;
                                state.inline_frames.push(InlineFrameEntry {
                                    parent: parent_inline_frame_id,
                                    caller_bci: bci as u32,
                                    class_ptr: c_class_ptr,
                                    method_ptr: c_method_ptr,
                                });
                                state.total_inlined_instructions += charge;
                                *active_methods.entry(callee_key).or_insert(0) += 1;
                                let empty_params = AHashMap::default();
                                let indy_child_params = call_arg_types
                                    .get(&bci)
                                    .map_or(&empty_params, |a| &a.child_params);
                                // `invokedynamic` DirectCall targets (synthetic thunks and
                                // JDK 25 `String$$StringConcat` / `TypeSwitch` hidden classes)
                                // represent the call site's own generated body and should not
                                // lose an inline depth level to enclosing lambda wrappers.
                                let child_depth = depth;
                                let r = precount_method(
                                    state,
                                    isa,
                                    inliner,
                                    bundle,
                                    active_methods,
                                    child_scope_id,
                                    child_inline_frame_id,
                                    child_depth,
                                    child_budget,
                                    callee_cf,
                                    callee_method,
                                    c_class_ptr,
                                    c_method_ptr,
                                    false,
                                    in_entry_block,
                                    Some(callee_analysis),
                                    indy_child_params,
                                );
                                if let Some(cnt) = active_methods.get_mut(&callee_key) {
                                    *cnt -= 1;
                                    if *cnt == 0 {
                                        active_methods.remove(&callee_key);
                                    }
                                }
                                match r {
                                    Ok(child_shadow) if child_shadow <= child_budget => {
                                        state.indy_plan.insert(
                                            (scope_id, bci),
                                            IndyPlanEntry::DirectCall {
                                                target_class_ptr: c_class_ptr,
                                                target_method_ptr: c_method_ptr,
                                                has_receiver_null_check,
                                                child_scope_id,
                                                child_inline_frame_id,
                                            },
                                        );
                                        if let Some(o) = &owner {
                                            state.retained_owners.push(Arc::clone(o));
                                        }
                                        if let Some(o) = callee_owner {
                                            state.retained_owners.push(o);
                                        }
                                        direct_res = Ok(Some(child_shadow));
                                    }
                                    Ok(_) => {
                                        state.rollback(&saved_cp, child_scope_id);
                                    }
                                    Err(err) => {
                                        state.rollback(&saved_cp, child_scope_id);
                                        direct_res = Err(err);
                                    }
                                }
                            };
                            let _ = inliner.with_indy_direct(
                                target_class_ptr,
                                target_method_ptr,
                                &mut try_direct,
                            );
                            if let Some(child_shadow) = direct_res? {
                                max_child_shadow = max_child_shadow.max(child_shadow);
                                continue;
                            }
                        }
                        ResolvedIndyTarget::Construct { .. }
                        | ResolvedIndyTarget::DirectCall { .. } => {}
                    }
                }
                state.indy_count += 1;
                state.has_allocs = true;
                if is_hot {
                    state.has_hot_allocs = true;
                }
                let (_, nat_idx) = constant_pool.try_get_invoke_dynamic(*cp_idx)?;
                let (_, desc_idx) = constant_pool.try_get_name_and_type(*nat_idx)?;
                let desc = constant_pool.try_get_utf8(*desc_idx)?;
                let (ps, _) = FieldType::parse_method_descriptor(desc)?;
                // Reserve +1 slot for prepending newly allocated receiver in `IndyIc::CONSTRUCT_FAST`.
                let nargs = ps.len() + 1;
                self_max_call_args = self_max_call_args.max(nargs);
                state.max_call_args = state.max_call_args.max(nargs);
            }
            _ => {
                if let Some(target) = CallTarget::from_instruction(ins)
                    && classify_intrinsic(
                        constant_pool,
                        target,
                        inliner.is_object_init_noop(declaring_class_ptr),
                        isa.has_native_fma(),
                        inliner.resolve_string_layout().is_some(),
                    )
                    .is_none()
                {
                    let (cp_idx, has_recv, kind_code) = call_target_info(target);
                    let is_tail_self_call = root_ret_type.as_ref().is_some_and(|ret| {
                        instructions
                            .get(ins_idx + 1)
                            .is_some_and(|next| return_matches_instruction(ret.as_ref(), next))
                            && is_direct_self_call(class_file, method, target)
                    });
                    if is_tail_self_call {
                        state.tail_self_call_bcis.insert(bci);
                        state.has_loops = true;
                        state.call_count += 1;
                        state.hot_call_count += 1;
                        let (ps, _) = call_signature(constant_pool, target)?;
                        let nargs = ps.len() + usize::from(has_recv);
                        self_max_call_args = self_max_call_args.max(nargs);
                        state.max_call_args = state.max_call_args.max(nargs);
                        continue;
                    }
                    let is_object_get_class = super::super::is_object_get_class_call(
                        constant_pool,
                        target,
                        inliner,
                        declaring_class_ptr,
                    );
                    let is_string_hash_code = inliner.resolve_string_layout().is_some()
                        && super::super::is_string_hash_code_call(constant_pool, target);
                    let is_string_substring = inliner
                        .resolve_string_layout()
                        .is_some_and(|sl| sl.compact_strings)
                        && super::super::is_string_substring_call(constant_pool, target);
                    let is_integer_value_of = inliner.resolve_integer_layout().is_some()
                        && super::super::is_integer_value_of_call(constant_pool, target);
                    let is_reference_refers_to =
                        inliner.resolve_reference_referent_offset().is_some()
                            && super::super::is_reference_refers_to_call(
                                constant_pool,
                                target,
                                inliner,
                                declaring_class_ptr,
                            );
                    let is_unsafe_inline =
                        super::super::calls::unsafe_intrinsics::is_unsafe_inline_op(
                            constant_pool,
                            target,
                        );
                    let is_fast_jdk_intrinsic = is_string_hash_code
                        || is_string_substring
                        || is_integer_value_of
                        || is_reference_refers_to
                        || is_unsafe_inline;
                    if is_string_substring || is_integer_value_of {
                        state.has_allocs = true;
                        if is_hot {
                            state.has_hot_allocs = true;
                        }
                    }
                    let is_vector_inline = crate::fast::simd::supports_simd_128(isa)
                        && crate::fast::simd::classify_vector_inline_op(
                            constant_pool,
                            target,
                            isa.has_native_fma(),
                        )
                        .is_some();
                    let call_site_args = call_arg_types.get(&bci);
                    let call_recv_type = call_site_args.and_then(|a| a.recv.as_ref());
                    let exact_recv_tid = match call_recv_type {
                        Some(KnownParamType::Exact(tid)) => Some(*tid),
                        _ => None,
                    };
                    let has_exact_arg = call_site_args.is_some_and(|a| {
                        a.child_params.iter().any(|(&slot, t)| {
                            (!has_recv || slot >= 1) && matches!(t, KnownParamType::Exact(_))
                        })
                    });
                    let mut observed_direct_callee = false;
                    let inlined_shadow = if !is_vector_inline
                        && !is_object_get_class
                        && !is_fast_jdk_intrinsic
                        && is_hot
                        && depth < state.max_inline_depth + 2
                        && let Some(child_budget) = remaining_shadow_budget
                            .checked_sub(base_self_roots + self_max_call_args)
                        && child_budget > 0
                    {
                        let mut attempt_res: Result<Option<usize>> = Ok(None);
                        let mut attempt = |callee_cf: &ClassFile<'_>,
                                           callee_method: &Method,
                                           callee_class_ptr: usize,
                                           callee_method_ptr: usize,
                                           callee_kind: InlineCalleeKind,
                                           exact_tid: Option<u32>,
                                           owner: Option<Arc<dyn Any + Send + Sync>>| {
                            if callee_kind == InlineCalleeKind::Direct {
                                observed_direct_callee = true;
                            }
                            let callee_key = method_inline_key(callee_class_ptr, callee_method);
                            let callee_is_sync = callee_method
                                .access_flags
                                .contains(MethodAccessFlags::SYNCHRONIZED);
                            let is_sync_static = callee_is_sync
                                && callee_method
                                    .access_flags
                                    .contains(MethodAccessFlags::STATIC);
                            let active_count = active_methods.get(&callee_key).copied().unwrap_or(0);
                            // Allow bounded 1-level direct self-recursion inlining (matching
                            // HotSpot C2's `MaxRecursiveInlineLevel = 1`) for small non-sync
                            // methods at depth 0.
                            let self_rec_allowed = active_count == 1
                                && callee_kind == InlineCalleeKind::Direct
                                && !callee_is_sync
                                && (depth == 0 || exact_tid.is_some());
                            if is_sync_static || !FastCompiler::can_compile(callee_cf, callee_method)
                            {
                                return;
                            }
                            let Some((callee_code, callee_exc_table)) =
                                extract_inline_code(callee_method)
                            else {
                                return;
                            };
                            let callee_analysis = analyze_bytecode(
                                callee_code,
                                callee_exc_table,
                                callee_class_ptr,
                                inliner,
                                true,
                            );
                            let callee_has_loop = callee_code.iter().enumerate().any(|(i, ins)| {
                                callee_analysis.reachable[i]
                                    && ins.branch_offsets().any(|off| off <= 0)
                                    && callee_analysis.folded_branch[i] != Some(false)
                            });
                            let callee_live_insns = callee_analysis.live_insns;
                            let allow_stabilized_loop_bundle = callee_has_loop
                                && !state.is_bundled_callee
                                && state.root_has_loop
                                && inliner
                                    .is_stabilized_loop_callee(callee_class_ptr, callee_method_ptr);
                            let can_bundle = state.is_wasm32
                                && state.is_tier2
                                && (!callee_has_loop || allow_stabilized_loop_bundle)
                                && callee_analysis.has_reachable_return
                                && callee_live_insns <= 512;
                            let pure_gc_free_nothrow = can_bundle
                                && is_pure_gc_free_nothrow(
                                    callee_cf,
                                    callee_method,
                                    callee_class_ptr,
                                    callee_code,
                                    callee_exc_table,
                                    &callee_analysis,
                                    callee_has_loop,
                                    inliner,
                                );
                            let mut try_partial_or_bundle =
                                |state: &mut PrecountState,
                                 bundle: &mut Option<&mut WasmBundleCollector>,
                                 owner: Option<Arc<dyn Any + Send + Sync>>|
                                 -> bool {
                                    if let Some((guards, guard_owners)) =
                                        extract_partial_early_return_guards(
                                            callee_cf,
                                            callee_method,
                                            callee_class_ptr,
                                            callee_code,
                                            callee_exc_table,
                                            has_recv,
                                            inliner,
                                        )
                                    {
                                        state.inline_plan.insert(
                                            (scope_id, bci),
                                            InlinePlanEntry::PartialEarlyReturn {
                                                guards,
                                                kind: callee_kind,
                                            },
                                        );
                                        state.retained_owners.extend(owner);
                                        state.retained_owners.extend(guard_owners);
                                        attempt_res = Ok(Some(0));
                                        return true;
                                    }
                                    if !can_bundle {
                                        return false;
                                    }
                                    if let Some(collector) = bundle.as_deref_mut()
                                        && let Some(wasm_func_idx) = collector.register(
                                            callee_class_ptr,
                                            callee_method_ptr,
                                            callee_live_insns,
                                            owner,
                                        )
                                    {
                                        state.inline_plan.insert(
                                            (scope_id, bci),
                                            InlinePlanEntry::BundledCall {
                                                wasm_func_idx,
                                                kind: callee_kind,
                                                pure_gc_free_nothrow,
                                            },
                                        );
                                        attempt_res = Ok(Some(0));
                                        return true;
                                    }
                                    false
                                };
                            let has_monitor_ops = callee_code.iter().any(|i| {
                                matches!(i, Instruction::Monitorenter | Instruction::Monitorexit)
                            });
                            if (active_count > 0 && !self_rec_allowed)
                                || (is_sync && callee_is_sync)
                                || (state.is_wasm32 && callee_is_sync && bundle.is_some())
                                || has_monitor_ops
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            if state.is_wasm32 && !state.is_tier2 && !callee_exc_table.is_empty() {
                                return;
                            }
                            let callee_hot_calls = if callee_exc_table.is_empty() {
                                0
                            } else {
                                callee_code
                                    .iter()
                                    .enumerate()
                                    .filter(|&(i, ins)| {
                                        callee_analysis.reachable[i]
                                            && callee_analysis.is_hot[i]
                                            && matches!(
                                                ins,
                                                Instruction::Invokevirtual(_)
                                                    | Instruction::Invokespecial(_)
                                                    | Instruction::Invokestatic(_)
                                                    | Instruction::Invokeinterface(_, _)
                                                    | Instruction::Invokedynamic(_)
                                            )
                                    })
                                    .count()
                            };
                            if (state.in_partial_mega
                                || (state.is_bundled_callee
                                    && (callee_analysis.hot_insns > 64
                                        || callee_hot_calls > 2
                                        || callee_has_loop)))
                                && !callee_exc_table.is_empty()
                                && can_bundle
                                && try_partial_or_bundle(state, bundle, owner.clone())
                            {
                                return;
                            }
                            let allow_higher_order_loop = !state.is_wasm32
                                && state.is_tier2
                                && has_exact_arg
                                && callee_exc_table.is_empty()
                                && callee_analysis.hot_insns < 32;
                            let allow_entry_init_loop =
                                in_entry_block && !state.is_wasm32 && callee_exc_table.is_empty();
                            let disallow_nested_loop = caller_has_loops_or_handlers
                                && !self_rec_allowed
                                && !allow_higher_order_loop
                                && !allow_entry_init_loop
                                && (!callee_exc_table.is_empty()
                                    || callee_analysis.hot_insns >= 20);
                            // Never let Tier-1 inline a call-containing looping callee into a
                            // loop-free wrapper (such as a synthetic lambda body): the looping
                            // callee will compile to Tier-2 with full devirtualization and indy
                            // inlining, whereas inlining it into a Tier-1 wrapper would hijack
                            // execution with an unoptimized Tier-1 copy of the loop. Call-free
                            // leaf loops remain eligible for Tier-1 inlining.
                            let callee_has_hot_call = callee_has_loop
                                && !state.is_tier2
                                && !caller_has_loops_or_handlers
                                && callee_code.iter().enumerate().any(|(i, ins)| {
                                    callee_analysis.reachable[i]
                                        && callee_analysis.is_hot[i]
                                        && matches!(
                                            ins,
                                            Instruction::Invokevirtual(_)
                                                | Instruction::Invokespecial(_)
                                                | Instruction::Invokestatic(_)
                                                | Instruction::Invokeinterface(_, _)
                                                | Instruction::Invokedynamic(_)
                                        )
                                });
                            if callee_has_loop
                                && (disallow_nested_loop
                                    || callee_has_hot_call
                                    || (state.is_wasm32 && !callee_exc_table.is_empty()))
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            // On `wasm32`, avoid pulling deep looping callees (`depth >= 2`) into
                            // loop-free methods so hot loop-free wrappers stay compact and skip
                            // per-call cooperative loop-chunk prologue/epilogue bookkeeping.
                            if state.is_wasm32
                                && depth >= 2
                                && !caller_has_loops_or_handlers
                                && callee_has_loop
                                && callee_analysis.hot_insns >= 12
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            let trivial = is_trivial_accessor(
                                callee_code,
                                callee_exc_table,
                                &callee_analysis,
                            );
                            let callee_is_pure_leaf = callee_exc_table.is_empty()
                                && !callee_has_loop
                                && !callee_code.iter().enumerate().any(|(i, ins)| {
                                    callee_analysis.reachable[i]
                                        && callee_analysis.is_hot[i]
                                        && CallTarget::from_instruction(ins).is_some()
                                });
                            let repeated_size_cap = if callee_is_pure_leaf { 24 } else { 12 };
                            if !trivial
                                && !allow_higher_order_loop
                                && depth >= 1
                                && callee_analysis.hot_insns > repeated_size_cap
                                && repeated_call_counts.get(&cp_idx).copied().unwrap_or(0) >= 3
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            if !trivial && depth >= state.max_inline_depth {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            // Inside N-way partial-mega `br_table` targets, never inline a
                            // non-trivial wrapper that contains 2+ hot non-intrinsic calls (e.g.
                            // `Pointer.get32` calling `get` + `Segment.getDoubleWord`), since
                            // splitting 1 call into 2 uninlined calls is strictly worse than calling
                            // the optimized leaf wrapper (or bundled intra-module Wasm function).
                            // Tiny `<= 16`-insn `Direct` (final/private/static) wrappers whose
                            // sub-calls inline cleanly (e.g. `if/else` accessor dispatchers) are
                            // still attempted and rolled back by `reject_for_wasm_call_ic` if any
                            // real call remains.
                            let tiny_direct_wrapper = callee_kind == InlineCalleeKind::Direct
                                && callee_analysis.hot_insns <= 16
                                && callee_exc_table.is_empty()
                                && !callee_has_loop;
                            if !trivial
                                && !tiny_direct_wrapper
                                && state.in_partial_mega
                                && callee_code
                                    .iter()
                                    .enumerate()
                                    .filter(|&(i, ins)| {
                                        callee_analysis.is_hot[i]
                                            && CallTarget::from_instruction(ins).is_some_and(|t| {
                                                classify_intrinsic(
                                                    &callee_cf.constant_pool,
                                                    t,
                                                    inliner.is_object_init_noop(callee_class_ptr),
                                                    isa.has_native_fma(),
                                                    inliner.resolve_string_layout().is_some(),
                                                )
                                                .is_none()
                                            })
                                    })
                                    .count()
                                    >= 2
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            let uncond_hot_calls = callee_code
                                .iter()
                                .enumerate()
                                .filter(|&(i, ins)| {
                                    callee_analysis.reachable[i]
                                        && callee_analysis.is_hot[i]
                                        && matches!(
                                            ins,
                                            Instruction::Invokevirtual(_)
                                                | Instruction::Invokespecial(_)
                                                | Instruction::Invokestatic(_)
                                                | Instruction::Invokeinterface(_, _)
                                                | Instruction::Invokedynamic(_)
                                        )
                                })
                                .count();
                            let callee_keeps_bundled_leaf = state.is_wasm32
                                && state.is_bundled_callee
                                && !state.root_has_loop
                                && !callee_has_loop
                                && callee_analysis.hot_insns <= 64
                                && (uncond_hot_calls == 0
                                    || (uncond_hot_calls <= 2 && state.hot_call_count == 0));
                            let callee_is_tiny_leaf = (callee_analysis.hot_insns <= 24
                                && callee_exc_table.is_empty()
                                && !callee_has_loop)
                                || callee_keeps_bundled_leaf;
                            if !trivial
                                && !callee_is_tiny_leaf
                                && state.is_wasm32
                                && state.is_bundled_callee
                                && !state.root_has_loop
                                && (state.hot_call_count >= 4 || state.call_count >= 48)
                                && can_bundle
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            if !trivial
                                && state.root_is_sync_no_loop
                                && !in_entry_block
                                && (callee_analysis.hot_insns > 16 || callee_has_loop)
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            let size_limit = if self_rec_allowed {
                                if depth == 0 { 48 } else { 16 }
                            } else {
                                inline_instruction_budget(
                                    depth,
                                    state.wide_inline_budget,
                                    state.is_wasm32,
                                )
                            };
                            let insn_charge = if trivial {
                                1
                            } else {
                                callee_analysis.hot_insns
                            };
                            let total_cap = if trivial {
                                state.max_total_inline_instructions + 256
                            } else if callee_keeps_bundled_leaf {
                                state.max_total_inline_instructions + 192
                            } else {
                                state.max_total_inline_instructions
                            };
                            let max_live_insns = if state.is_wasm32 && !state.is_tier2 {
                                64
                            } else {
                                384
                            };
                            if !callee_analysis.has_reachable_return
                                || callee_analysis.live_insns > max_live_insns
                                || (!trivial && callee_analysis.hot_insns > size_limit)
                                || state.total_inlined_instructions + insn_charge > total_cap
                            {
                                let _ = try_partial_or_bundle(state, bundle, owner);
                                return;
                            }
                            let child_scope_id = state.next_scope_id;
                            state.next_scope_id += 1;
                            let saved_inline_frames = state.inline_frames.len();
                            let child_inline_frame_id = (saved_inline_frames + 1) as u32;
                            state.inline_frames.push(InlineFrameEntry {
                                parent: parent_inline_frame_id,
                                caller_bci: bci as u32,
                                class_ptr: callee_class_ptr,
                                method_ptr: callee_method_ptr,
                            });
                            let saved_inlined_insns = state.total_inlined_instructions;
                            state.total_inlined_instructions += insn_charge;
                            // Tiny non-synchronized delegation wrappers (<= 8 hot instructions, or
                            // <= 12 loop-free forwarding helpers such as multi-argument indy
                            // wrappers, or a tiny loop-free `depth == 0` lambda/bridge thunk
                            // forwarding into the actual target method) do not consume an inline
                            // depth level so multi-layer OOP/lambda forwarding chains still reach
                            // leaf logic with the same budgets as direct invocation.
                            // On `wasm32`, reserve the bonus for Tier-2+ and bound loop-free
                            // callers to `depth < 2` so deep try/catch callees are not duplicated
                            // across dozens of loop-free wrappers.
                            let tiny_root_forwarder = depth == 0
                                && !caller_has_loops_or_handlers
                                && instructions.len() <= 12;
                            let allow_free_depth = !self_rec_allowed
                                && (!state.is_wasm32 || state.is_tier2)
                                && (exact_tid.is_none() || depth < 2)
                                && (callee_analysis.hot_insns <= 8
                                    || (!callee_has_loop && callee_analysis.hot_insns <= 12)
                                    || tiny_root_forwarder)
                                && callee_exc_table.is_empty()
                                && active_methods.len() < 12;
                            let child_depth = if callee_is_sync {
                                state.max_inline_depth
                            } else if allow_free_depth {
                                depth
                            } else {
                                depth + 1
                            };
                            *active_methods.entry(callee_key).or_insert(0) += 1;
                            let empty_child_params = AHashMap::default();
                            let child_param_types = call_site_args
                                .map_or(&empty_child_params, |a| &a.child_params);
                            let res = precount_method(
                                state,
                                isa,
                                inliner,
                                bundle,
                                active_methods,
                                child_scope_id,
                                child_inline_frame_id,
                                child_depth,
                                child_budget,
                                callee_cf,
                                callee_method,
                                callee_class_ptr,
                                callee_method_ptr,
                                false,
                                in_entry_block,
                                Some(callee_analysis),
                                child_param_types,
                            );
                            if let Some(cnt) = active_methods.get_mut(&callee_key) {
                                *cnt -= 1;
                                if *cnt == 0 {
                                    active_methods.remove(&callee_key);
                                }
                            }
                            let extra_sync_roots = if callee_method
                                .access_flags
                                .contains(MethodAccessFlags::SYNCHRONIZED)
                            {
                                2usize
                            } else {
                                0usize
                            };
                            match res {
                                Ok(child_shadow)
                                    if child_shadow.saturating_add(extra_sync_roots)
                                        <= child_budget =>
                                {
                                    state.inline_plan.insert(
                                        (scope_id, bci),
                                        InlinePlanEntry::Unconditional {
                                            child_scope_id,
                                            child_inline_frame_id,
                                            kind: callee_kind,
                                            exact_tid,
                                        },
                                    );
                                    if let Some(o) = owner {
                                        state.retained_owners.push(o);
                                    }
                                    attempt_res =
                                        Ok(Some(child_shadow.saturating_add(extra_sync_roots)));
                                }
                                Ok(_) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                    state.total_inlined_instructions = saved_inlined_insns;
                                    let _ = try_partial_or_bundle(state, bundle, owner);
                                }
                                Err(err) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                    state.total_inlined_instructions = saved_inlined_insns;
                                    attempt_res = Err(err);
                                }
                            }
                        };
                        let mut found_uncond = false;
                        if matches!(target, CallTarget::Virtual(_) | CallTarget::Interface(_, _))
                            && let Some(tid) = exact_recv_tid
                        {
                            let mut tried_exact = false;
                            let _ = inliner.with_tids_callees(
                                declaring_class_ptr,
                                kind_code,
                                cp_idx,
                                &[tid],
                                &mut |_, cf, m, cptr, mptr, owner| {
                                    if !tried_exact {
                                        tried_exact = true;
                                        found_uncond = true;
                                        attempt(
                                            cf,
                                            m,
                                            cptr,
                                            mptr,
                                            InlineCalleeKind::Direct,
                                            Some(tid),
                                            owner,
                                        );
                                    }
                                },
                            );
                        }
                        if !found_uncond {
                            found_uncond = inliner.with_inline_callee(
                                declaring_class_ptr,
                                kind_code,
                                cp_idx,
                                &mut |cf, m, cptr, mptr, kind, owner| {
                                    attempt(cf, m, cptr, mptr, kind, None, owner);
                                },
                            );
                        }
                        let uncond_shadow = attempt_res?;
                        let exact_recv_slice = exact_recv_tid.map(|t| [t]);
                        let known_recv_tids: Option<&[u32]> = match call_recv_type {
                            Some(KnownParamType::Speculative(tids)) => Some(tids.as_slice()),
                            Some(KnownParamType::Exact(_)) => {
                                exact_recv_slice.as_ref().map(<[u32; 1]>::as_slice)
                            }
                            None => None,
                        };
                        if found_uncond && uncond_shadow.is_some() {
                            uncond_shadow
                        } else if !found_uncond
                            && (!state.root_is_sync_no_loop || in_entry_block)
                            && (depth < state.max_inline_depth
                                || (known_recv_tids.is_some() && depth <= state.max_inline_depth))
                            && matches!(
                                target,
                                CallTarget::Virtual(_) | CallTarget::Interface(_, _)
                            )
                        {
                            precount_speculative_call(
                                state,
                                isa,
                                inliner,
                                bundle,
                                active_methods,
                                scope_id,
                                bci,
                                parent_inline_frame_id,
                                depth,
                                child_budget,
                                declaring_class_ptr,
                                kind_code,
                                cp_idx,
                                caller_has_loops_or_handlers,
                                known_recv_tids,
                                call_site_args.map(|a| &a.child_params),
                            )?
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    if let Some(child_shadow) = inlined_shadow {
                        max_child_shadow = max_child_shadow.max(child_shadow);
                    }
                    let plan_entry = state.inline_plan.get(&(scope_id, bci));
                    let is_direct_inlined = matches!(
                        plan_entry,
                        Some(InlinePlanEntry::Unconditional {
                            kind: InlineCalleeKind::Direct,
                            ..
                        })
                    );
                    let is_direct_bundled = matches!(
                        plan_entry,
                        Some(InlinePlanEntry::BundledCall {
                            kind: InlineCalleeKind::Direct,
                            ..
                        })
                    );
                    let is_partial_early_return_cha = matches!(
                        plan_entry,
                        Some(InlinePlanEntry::PartialEarlyReturn {
                            kind: InlineCalleeKind::ChaSpeculative,
                            ..
                        })
                    );
                    let has_real_call = plan_entry.is_none()
                        || matches!(
                            plan_entry,
                            Some(InlinePlanEntry::BundledCall {
                                pure_gc_free_nothrow: false,
                                ..
                            })
                        )
                        || matches!(
                            plan_entry,
                            Some(InlinePlanEntry::Guarded { targets, .. })
                                if targets.iter().any(|t| matches!(
                                    t.body,
                                    GuardedTargetBody::BundledCall {
                                        pure_gc_free_nothrow: false,
                                        ..
                                    }
                                ))
                        );
                    let is_fast_leaf_call = !state.fast_leaf_ids.is_empty()
                        && match plan_entry {
                            Some(InlinePlanEntry::BundledCall {
                                wasm_func_idx,
                                pure_gc_free_nothrow: false,
                                ..
                            }) => state.fast_leaf_ids.contains(wasm_func_idx),
                            Some(InlinePlanEntry::Guarded { targets, .. }) => {
                                targets.iter().all(|t| match t.body {
                                    GuardedTargetBody::Inline { .. }
                                    | GuardedTargetBody::BundledCall {
                                        pure_gc_free_nothrow: true,
                                        ..
                                    } => true,
                                    GuardedTargetBody::BundledCall { wasm_func_idx, .. } => {
                                        state.fast_leaf_ids.contains(&wasm_func_idx)
                                    }
                                })
                            }
                            _ => false,
                        };
                    let has_unconditional_entry_call = has_real_call
                        && !is_fast_leaf_call
                        && !matches!(
                            plan_entry,
                            Some(InlinePlanEntry::Guarded { targets, .. })
                                if targets.iter().any(|t| match t.body {
                                    GuardedTargetBody::Inline { .. }
                                    | GuardedTargetBody::BundledCall {
                                        pure_gc_free_nothrow: true,
                                        ..
                                    } => true,
                                    GuardedTargetBody::BundledCall { wasm_func_idx, .. } => {
                                        state.fast_leaf_ids.contains(&wasm_func_idx)
                                    }
                                })
                        );
                    if !is_direct_inlined {
                        // Only non-static `athrow`-only tails (`!reaches_return`) lower directly
                        // to `emit_slow_invoke` with a null `CallIc`; `invokestatic` calls (e.g.,
                        // singleton exception factories) and recoverable `catch` handlers keep
                        // full `CallIc` slots so they dispatch natively without trapping.
                        if analysis.reaches_return[ins_idx]
                            || matches!(target, CallTarget::Static(_))
                        {
                            let is_direct_self = plan_entry.is_none()
                                && inliner.is_statically_bound_self_call(
                                    declaring_class_ptr,
                                    kind_code,
                                    cp_idx,
                                );
                            if is_direct_self {
                                state.has_direct_self_call = true;
                            }
                            if !is_direct_bundled {
                                state.call_count += if is_partial_early_return_cha { 2 } else { 1 };
                            }
                            if is_hot && has_real_call && !is_object_get_class {
                                state.hot_call_count += 1;
                                if matches!(
                                    target,
                                    CallTarget::Virtual(_) | CallTarget::Interface(_, _)
                                ) && !observed_direct_callee
                                    && !is_direct_self
                                {
                                    state.has_speculatable_call_sites = true;
                                }
                                if is_fast_leaf_call {
                                    state.fast_leaf_hot_calls += 1;
                                }
                                if in_entry_block && has_unconditional_entry_call {
                                    state.has_entry_call = true;
                                }
                            }
                        }
                        let (ps, _) = call_signature(constant_pool, target)?;
                        let nargs = ps.len() + usize::from(has_recv);
                        self_max_call_args = self_max_call_args.max(nargs);
                        state.max_call_args = state.max_call_args.max(nargs);
                    }
                }
            }
        }
    }

    state.scope_analyses.insert(scope_id, analysis);
    Ok(base_self_roots + self_max_call_args + max_child_shadow)
}
