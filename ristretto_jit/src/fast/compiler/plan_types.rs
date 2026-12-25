//! Compile-time planning, precount, inline-plan, deopt-chain, and exception-dispatch types.

use super::pipeline::BytecodeAnalysis;
use super::{InlineCalleeKind, MAX_INLINE_DEPTH, MAX_TOTAL_INLINE_INSTRUCTIONS, ResolvedAllocInfo};
use crate::fast::abi::{FastFieldKind, FastValueKind, InlineFrameEntry};
use ahash::{AHashMap, AHashSet};
use cranelift::prelude::{Block, Value, Variable};
use std::any::Any;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct IcCursors {
    pub(super) alloc: usize,
    pub(super) field: usize,
    pub(super) static_slot: usize,
    pub(super) type_check: usize,
    pub(super) aastore: usize,
    pub(super) ldc: usize,
    pub(super) call: usize,
    pub(super) indy: usize,
}

/// How a single [`GuardedTarget`] inside a guarded virtual/interface dispatch is lowered.
#[derive(Clone, Copy, Debug)]
pub(super) enum GuardedTargetBody {
    /// Inline the callee's bytecode directly into the caller's CFG.
    Inline {
        child_scope_id: usize,
        child_inline_frame_id: u32,
    },
    /// Emit a direct intra-module Wasm `call $wasm_func_idx` to a bundled callee function.
    BundledCall {
        wasm_func_idx: u32,
        pure_gc_free_nothrow: bool,
    },
}

/// Grouped speculative inline target: multiple concrete receiver `type_id`s that inherit the
/// exact same `(declaring_class, method)` share a single inlined body or bundled direct call.
#[derive(Clone, Debug)]
pub(super) struct GuardedTarget {
    pub(super) expected_type_ids: Vec<u32>,
    pub(super) body: GuardedTargetBody,
}

/// Pure value source inspected by a partially inlined early-return guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EarlyReturnGuardSource {
    /// Non-volatile instance field loaded from receiver `this` at constant `byte_offset`.
    ThisField {
        byte_offset: u32,
        kind: FastFieldKind,
    },
    /// Non-volatile static field loaded from pinned `cell_ptr` on an initialized class.
    StaticField { cell_ptr: usize, is_ref: bool },
    /// Direct parameter at `typed_args[arg_index]` (reference or int/sub-int).
    Arg { arg_index: usize, is_ref: bool },
}

/// Single guard step along a pure side-effect-free path from callee entry (`bci 0`) to `return`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct EarlyReturnGuard {
    pub(super) source: EarlyReturnGuardSource,
    /// `true` if the fast early-return path continues when the loaded value is zero / `null`;
    /// `false` if it continues when the loaded value is non-zero / non-null.
    pub(super) fast_if_zero: bool,
}

/// Planned inline expansion entry for a call site `(scope_id, bci)`.
#[derive(Clone, Debug)]
pub(super) enum InlinePlanEntry {
    /// Unconditional inlining (`Direct` static/special/final/private, `ChaSpeculative` unique, or
    /// proven exact concrete receiver type `exact_tid` propagated from `new`/`invokedynamic`).
    Unconditional {
        child_scope_id: usize,
        child_inline_frame_id: u32,
        kind: InlineCalleeKind,
        exact_tid: Option<u32>,
    },
    /// Partial inlining of a `void` callee's pure early-return guard prefix: when all guards hold,
    /// skip the call completely with zero frame/call overhead; otherwise fall back to a cold
    /// `CallIc` invocation of the full callee.
    PartialEarlyReturn {
        guards: Vec<EarlyReturnGuard>,
        kind: InlineCalleeKind,
    },
    /// Direct intra-module Wasm `call $wasm_func_idx` to a bundled callee in the same `.wasm`
    /// compilation unit (with optional CHA guard for `ChaSpeculative` callees).
    BundledCall {
        wasm_func_idx: u32,
        kind: InlineCalleeKind,
        pure_gc_free_nothrow: bool,
    },
    /// Profile-guided guarded virtual/interface inlining, grouped by unique resolved callee method.
    Guarded {
        targets: Vec<GuardedTarget>,
        /// Optional CHA-backed dominant target `(dom_target_idx, excluded_type_ids)`: when
        /// `cha_valid != 0` and `actual_tid` is not in `excluded_type_ids`, dispatch falls through
        /// directly to `targets[dom_target_idx]` with zero misses on any inheriting subclass.
        cha_dominant: Option<(usize, Vec<u32>)>,
    },
}

/// Planned Tier-2 direct lowering for a frozen `ConstantCallSite` `invokedynamic` site.
#[derive(Clone, Debug)]
pub(super) enum IndyPlanEntry {
    /// Direct allocation + inlined concrete constructor (eligible for Escape Analysis scalar
    /// replacement when the capturing lambda never escapes).
    Construct {
        alloc_info: ResolvedAllocInfo,
        ctor_class_ptr: usize,
        ctor_method_ptr: usize,
        child_scope_id: usize,
        child_inline_frame_id: u32,
    },
    /// Constant singleton heap object (e.g. stateless lambda) lowered to a single immediate load.
    ConstantObject { type_id: u32, encoded_ptr: u64 },
    /// Direct static/receiver method or compiled `MethodHandle`/`LambdaForm` thunk inlined directly.
    DirectCall {
        target_class_ptr: usize,
        target_method_ptr: usize,
        has_receiver_null_check: bool,
        child_scope_id: usize,
        child_inline_frame_id: u32,
    },
}

/// Callee queued to be compiled as function `wasm_func_idx` (`>= 1`) inside a multi-function
/// `wasm32` compilation unit.
pub(super) struct BundledCalleeEntry {
    pub(super) class_ptr: usize,
    pub(super) method_ptr: usize,
    pub(super) owner: Option<Arc<dyn Any + Send + Sync>>,
}

/// Collector deduplicating and bounding intra-module bundled callees compiled alongside a Tier-2+
/// `wasm32` root function (`func_idx = 0`).
pub(super) struct WasmBundleCollector {
    by_key: AHashMap<(usize, usize), u32>,
    pub(super) entries: Vec<BundledCalleeEntry>,
    max_funcs: usize,
    total_insns: usize,
    max_total_insns: usize,
    sealed: bool,
}

impl WasmBundleCollector {
    pub(super) fn new(
        root_key: Option<(usize, usize)>,
        max_funcs: usize,
        max_total_insns: usize,
    ) -> Self {
        let mut by_key = AHashMap::default();
        if let Some(key) = root_key {
            by_key.insert(key, 0);
        }
        Self {
            by_key,
            entries: Vec::new(),
            max_funcs,
            total_insns: 0,
            max_total_insns,
            sealed: false,
        }
    }

    pub(super) const fn seal(&mut self) {
        self.sealed = true;
    }

    pub(super) fn register(
        &mut self,
        class_ptr: usize,
        method_ptr: usize,
        live_insns: usize,
        owner: Option<Arc<dyn Any + Send + Sync>>,
    ) -> Option<u32> {
        let key = (class_ptr, method_ptr);
        if let Some(&existing) = self.by_key.get(&key) {
            return Some(existing);
        }
        if self.sealed
            || self.entries.len() >= self.max_funcs
            || self.total_insns.saturating_add(live_insns) > self.max_total_insns
        {
            return None;
        }
        let func_idx = (self.entries.len() + 1) as u32;
        self.by_key.insert(key, func_idx);
        self.total_insns = self.total_insns.saturating_add(live_insns);
        self.entries.push(BundledCalleeEntry {
            class_ptr,
            method_ptr,
            owner,
        });
        Some(func_idx)
    }

    pub(super) const fn checkpoint(&self) -> (usize, usize) {
        (self.entries.len(), self.total_insns)
    }

    pub(super) fn rollback(&mut self, checkpoint: (usize, usize)) {
        let (saved_len, saved_insns) = checkpoint;
        while self.entries.len() > saved_len {
            if let Some(entry) = self.entries.pop() {
                self.by_key.remove(&(entry.class_ptr, entry.method_ptr));
            }
        }
        self.total_insns = saved_insns;
    }
}

/// Runtime SSA state for a scalar-replaced `NoEscape` object allocation.
#[derive(Clone)]
pub(super) struct VirtualObject {
    pub(super) fields: AHashMap<u32, (Variable, FastFieldKind)>,
}

/// Active frame snapshot recorded in `EmitCtx::deopt_chain` so an uncommon trap inside any
/// depth of inlined code can serialize the exact outer->inner Java frame chain to `DEOPT_TRAP`.
///
/// Stores raw SSA values (`Option<Value>` for locals, `Value` for stack) and defers 64-bit
/// encoding (`encode_stack_value_to_u64`) strictly into cold `emit_deopt_trap` blocks so hot
/// inline paths emit zero serialization instructions.
#[derive(Clone)]
pub(super) struct ActiveDeoptParent {
    pub(super) class_ptr: usize,
    pub(super) method_ptr: usize,
    pub(super) caller_bci: u32,
    pub(super) locals: Vec<(u16, FastValueKind, Option<Value>)>,
    pub(super) stack: Vec<(FastValueKind, Value)>,
    pub(super) has_return_type: bool,
}

/// Tail self-recursion target descriptor enabling direct loop-backedge lowering for tail self-calls.
pub(super) struct TailCallTarget {
    pub(super) loop_block: Block,
    pub(super) param_slots: Vec<(usize, crate::control_flow_graph::StackType)>,
    pub(super) depth_var: Variable,
    pub(super) tail_bcis: AHashSet<usize>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent bytecode capability flags computed during precount for leaf-frame and prologue elision"
)]
pub(super) struct PrecountState {
    pub(super) alloc_count: usize,
    pub(super) field_count: usize,
    pub(super) static_count: usize,
    pub(super) type_check_count: usize,
    pub(super) aastore_count: usize,
    pub(super) ldc_count: usize,
    pub(super) call_count: usize,
    pub(super) hot_call_count: usize,
    pub(super) fast_leaf_hot_calls: usize,
    pub(super) has_entry_call: bool,
    pub(super) has_direct_self_call: bool,
    pub(super) has_speculatable_call_sites: bool,
    pub(super) fast_leaf_ids: AHashSet<u32>,
    pub(super) indy_count: usize,
    pub(super) max_call_args: usize,
    pub(super) next_scope_id: usize,
    pub(super) total_inlined_instructions: usize,
    pub(super) max_inline_depth: usize,
    pub(super) max_total_inline_instructions: usize,
    pub(super) is_tier2: bool,
    pub(super) wide_inline_budget: bool,
    pub(super) is_wasm32: bool,
    pub(super) is_bundled_callee: bool,
    pub(super) root_has_loop: bool,
    pub(super) root_is_sync_no_loop: bool,
    pub(super) has_loops: bool,
    pub(super) has_allocs: bool,
    pub(super) has_hot_allocs: bool,
    pub(super) has_ref_stores: bool,
    pub(super) has_hot_ref_stores: bool,
    pub(super) has_monitors: bool,
    pub(super) has_non_root_monitors: bool,
    pub(super) has_exception_handlers: bool,
    pub(super) has_unfolded_ic_slow: bool,
    pub(super) has_hot_unfolded_ic_slow: bool,
    pub(super) hot_ldc_count: usize,
    pub(super) hot_type_check_count: usize,
    pub(super) hot_aastore_count: usize,
    pub(super) in_partial_mega: bool,
    pub(super) inline_plan: AHashMap<(usize, usize), InlinePlanEntry>,
    pub(super) indy_plan: AHashMap<(usize, usize), IndyPlanEntry>,
    pub(super) inline_frames: Vec<InlineFrameEntry>,
    pub(super) retained_owners: Vec<Arc<dyn Any + Send + Sync>>,
    pub(super) tail_self_call_bcis: AHashSet<usize>,
    pub(super) scope_analyses: AHashMap<usize, BytecodeAnalysis>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "snapshot of independent PrecountState capability flags for speculative inline rollback"
)]
pub(super) struct PrecountCheckpoint {
    alloc_count: usize,
    field_count: usize,
    static_count: usize,
    type_check_count: usize,
    aastore_count: usize,
    ldc_count: usize,
    pub(super) call_count: usize,
    pub(super) hot_call_count: usize,
    fast_leaf_hot_calls: usize,
    has_entry_call: bool,
    has_direct_self_call: bool,
    has_speculatable_call_sites: bool,
    indy_count: usize,
    max_call_args: usize,
    total_inlined_instructions: usize,
    max_inline_depth: usize,
    max_total_inline_instructions: usize,
    has_loops: bool,
    has_allocs: bool,
    has_hot_allocs: bool,
    has_ref_stores: bool,
    has_hot_ref_stores: bool,
    has_monitors: bool,
    has_non_root_monitors: bool,
    has_exception_handlers: bool,
    has_unfolded_ic_slow: bool,
    has_hot_unfolded_ic_slow: bool,
    hot_ldc_count: usize,
    hot_type_check_count: usize,
    hot_aastore_count: usize,
    pub(super) inline_frames_len: usize,
    retained_owners_len: usize,
}

impl PrecountState {
    pub(super) fn checkpoint(&self) -> PrecountCheckpoint {
        PrecountCheckpoint {
            alloc_count: self.alloc_count,
            field_count: self.field_count,
            static_count: self.static_count,
            type_check_count: self.type_check_count,
            aastore_count: self.aastore_count,
            ldc_count: self.ldc_count,
            call_count: self.call_count,
            hot_call_count: self.hot_call_count,
            fast_leaf_hot_calls: self.fast_leaf_hot_calls,
            has_entry_call: self.has_entry_call,
            has_direct_self_call: self.has_direct_self_call,
            has_speculatable_call_sites: self.has_speculatable_call_sites,
            indy_count: self.indy_count,
            max_call_args: self.max_call_args,
            total_inlined_instructions: self.total_inlined_instructions,
            max_inline_depth: self.max_inline_depth,
            max_total_inline_instructions: self.max_total_inline_instructions,
            has_loops: self.has_loops,
            has_allocs: self.has_allocs,
            has_hot_allocs: self.has_hot_allocs,
            has_ref_stores: self.has_ref_stores,
            has_hot_ref_stores: self.has_hot_ref_stores,
            has_monitors: self.has_monitors,
            has_non_root_monitors: self.has_non_root_monitors,
            has_exception_handlers: self.has_exception_handlers,
            has_unfolded_ic_slow: self.has_unfolded_ic_slow,
            has_hot_unfolded_ic_slow: self.has_hot_unfolded_ic_slow,
            hot_ldc_count: self.hot_ldc_count,
            hot_type_check_count: self.hot_type_check_count,
            hot_aastore_count: self.hot_aastore_count,
            inline_frames_len: self.inline_frames.len(),
            retained_owners_len: self.retained_owners.len(),
        }
    }

    pub(super) fn rollback(&mut self, cp: &PrecountCheckpoint, child_scope_id: usize) {
        self.alloc_count = cp.alloc_count;
        self.field_count = cp.field_count;
        self.static_count = cp.static_count;
        self.type_check_count = cp.type_check_count;
        self.aastore_count = cp.aastore_count;
        self.ldc_count = cp.ldc_count;
        self.call_count = cp.call_count;
        self.hot_call_count = cp.hot_call_count;
        self.fast_leaf_hot_calls = cp.fast_leaf_hot_calls;
        self.has_entry_call = cp.has_entry_call;
        self.has_direct_self_call = cp.has_direct_self_call;
        self.has_speculatable_call_sites = cp.has_speculatable_call_sites;
        self.indy_count = cp.indy_count;
        self.max_call_args = cp.max_call_args;
        self.total_inlined_instructions = cp.total_inlined_instructions;
        self.max_inline_depth = cp.max_inline_depth;
        self.max_total_inline_instructions = cp.max_total_inline_instructions;
        self.has_loops = cp.has_loops;
        self.has_allocs = cp.has_allocs;
        self.has_hot_allocs = cp.has_hot_allocs;
        self.has_ref_stores = cp.has_ref_stores;
        self.has_hot_ref_stores = cp.has_hot_ref_stores;
        self.has_monitors = cp.has_monitors;
        self.has_non_root_monitors = cp.has_non_root_monitors;
        self.has_exception_handlers = cp.has_exception_handlers;
        self.has_unfolded_ic_slow = cp.has_unfolded_ic_slow;
        self.has_hot_unfolded_ic_slow = cp.has_hot_unfolded_ic_slow;
        self.hot_ldc_count = cp.hot_ldc_count;
        self.hot_type_check_count = cp.hot_type_check_count;
        self.hot_aastore_count = cp.hot_aastore_count;
        self.inline_frames.truncate(cp.inline_frames_len);
        self.retained_owners.truncate(cp.retained_owners_len);
        self.inline_plan.retain(|&(sid, _), _| sid < child_scope_id);
        self.indy_plan.retain(|&(sid, _), _| sid < child_scope_id);
        self.scope_analyses.retain(|&sid, _| sid < child_scope_id);
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "independent compilation-tier and target capability flags"
    )]
    pub(super) fn new(
        is_tier2: bool,
        wide_inline_budget: bool,
        is_mega_specialized: bool,
        is_wasm32: bool,
        root_has_loop: bool,
        root_is_sync_no_loop: bool,
        root_is_alloc_factory: bool,
        is_bundled_callee: bool,
    ) -> Self {
        Self {
            alloc_count: 0,
            field_count: 0,
            static_count: 0,
            type_check_count: 0,
            aastore_count: 0,
            ldc_count: 0,
            call_count: 0,
            hot_call_count: 0,
            fast_leaf_hot_calls: 0,
            has_entry_call: false,
            has_direct_self_call: false,
            has_speculatable_call_sites: false,
            fast_leaf_ids: AHashSet::default(),
            indy_count: 0,
            max_call_args: 0,
            next_scope_id: 1,
            total_inlined_instructions: 0,
            max_inline_depth: if is_bundled_callee {
                6
            } else if is_wasm32 {
                if wide_inline_budget {
                    if root_has_loop || is_mega_specialized {
                        6
                    } else if root_is_alloc_factory {
                        2
                    } else {
                        MAX_INLINE_DEPTH
                    }
                } else {
                    2
                }
            } else if wide_inline_budget {
                if root_has_loop || is_mega_specialized {
                    6
                } else {
                    MAX_INLINE_DEPTH
                }
            } else {
                3
            },
            max_total_inline_instructions: if is_bundled_callee {
                if root_has_loop && is_mega_specialized {
                    3200
                } else {
                    192
                }
            } else if is_mega_specialized {
                3200
            } else if is_wasm32 {
                if wide_inline_budget {
                    if root_has_loop {
                        1024
                    } else if root_is_alloc_factory {
                        48
                    } else {
                        200
                    }
                } else {
                    40
                }
            } else if wide_inline_budget {
                if root_has_loop { 1024 } else { 360 }
            } else {
                MAX_TOTAL_INLINE_INSTRUCTIONS
            },
            is_tier2,
            wide_inline_budget,
            is_wasm32,
            is_bundled_callee,
            root_has_loop,
            root_is_sync_no_loop,
            has_loops: false,
            has_allocs: false,
            has_hot_allocs: false,
            has_ref_stores: false,
            has_hot_ref_stores: false,
            has_monitors: false,
            has_non_root_monitors: false,
            has_exception_handlers: false,
            has_unfolded_ic_slow: false,
            has_hot_unfolded_ic_slow: false,
            hot_ldc_count: 0,
            hot_type_check_count: 0,
            hot_aastore_count: 0,
            in_partial_mega: false,
            inline_plan: AHashMap::default(),
            indy_plan: AHashMap::default(),
            inline_frames: Vec::new(),
            retained_owners: Vec::new(),
            tail_self_call_bcis: AHashSet::default(),
            scope_analyses: AHashMap::default(),
        }
    }
}

pub(super) struct PendingSafepoint {
    pub(super) trampoline: Block,
    pub(super) target_pc: usize,
    pub(super) real_block: Block,
    pub(super) stack_param_count: usize,
    pub(super) ref_param_indices: Vec<usize>,
}

pub(super) struct PendingExceptionDispatch {
    pub(super) dispatch_block: Block,
    pub(super) bci: usize,
    pub(super) matching_entries: Option<Vec<usize>>,
    /// Optional out-of-loop shared builtin throw blocks (`npe`, `aioobe`, `arith`) for inlined
    /// callees that unwind into `dispatch_block`.
    pub(super) lazy_npe: Option<Block>,
    pub(super) lazy_aioobe: Option<Block>,
    pub(super) lazy_arith: Option<Block>,
}

pub(super) enum ThrowPolicy<'a> {
    /// Dispatch through the current scope's `exception_table` first; if uncovered (or unmatched),
    /// unwind to `epilogue_block` (`fallback == None`, root method) or lazily create/jump to
    /// `fallback` (`Some(slot)`, inlined callee with its own `exception_table`).
    Local {
        fallback: Option<&'a mut Option<Block>>,
    },
    DirectEpilogue,
    LazyDispatch(&'a mut Option<Block>),
}
