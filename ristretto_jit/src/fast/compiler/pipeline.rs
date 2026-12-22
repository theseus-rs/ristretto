//! Compilation pipeline and precount/inlining analysis for [`FastCompiler`].

#[cfg(not(target_family = "wasm"))]
use super::ENABLE_VERIFIER;
use super::NoInline;
use super::dispatch::{
    decode_raw_to_stack_type, emit_bytecode_loop, field_type_to_stack_type,
    field_type_to_value_kind,
};
use super::ea;
use super::{
    EmitCtx, FastCompiler, FastHelpers, GuardedTarget, IcCursors, InlineCalleeKind,
    InlinePlanEntry, InlineProvider, LeafShadowMeta, PendingExceptionDispatch, PrecountState,
    ShadowState, TailCallTarget, ThrowPolicy, VirtualObject, call_target_info,
    class_has_final_instance_fields, classify_intrinsic, emit_inline_thin_monitorenter,
    emit_inline_thin_monitorexit, i64_to_ptr, inline_instruction_budget, method_inline_key,
    ptr_to_i64,
};
#[cfg(target_family = "wasm")]
use super::{jit_cos, jit_drem, jit_frem, jit_sin};
#[cfg(not(target_family = "wasm"))]
use crate::Error::UnsupportedTargetISA;
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedMethod};
use crate::Result;
use crate::control_flow_graph::{self, InstructionControlFlow, StackType};
#[cfg(target_family = "wasm")]
use crate::fast::abi::symbols;
use crate::fast::abi::{
    AbiLayout, DeoptSite, FastFieldKind, FastFunction, FastIcTable, FastJitContext,
    FastShadowFrame, FastValueKind, FlatHeapAbi, InlineFrameEntry, MAX_FAST_CALL_DEPTH,
    MAX_REG_ARGS,
};
use crate::fast::arena::HelperDecls;
#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::{ArenaStats, SharedJitArena};
use crate::fast::wasm_backend::{
    CompileTarget, CompiledWasmModule, Wasm32Target, WasmEmitOptions, compile_clif_to_wasm,
};
use crate::instruction::{CallTarget, call_signature, resolve_field_descriptor};
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    BlockArg, MemFlagsData, StackSlot, StackSlotData, StackSlotKind, UserFuncName,
};
#[cfg(not(target_family = "wasm"))]
use cranelift::codegen::isa::TargetIsa;
#[cfg(not(target_family = "wasm"))]
use cranelift::codegen::settings::Flags;
use cranelift::prelude::*;
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, FieldType, Method, MethodAccessFlags,
};
use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;
#[cfg(target_family = "wasm")]
use std::sync::atomic::Ordering;

/// Per-scope bytecode reachability and hot/cold region classification shared between
/// `precount_method` and `emit_bytecode_loop` so IC slot counts and dead-branch pruning stay in
/// exact lockstep.
pub(super) struct BytecodeAnalysis {
    /// Whether instruction index `i` is reachable from entry (including via exception handlers)
    /// after folding compile-time constant `static final` primitive branches.
    pub(super) reachable: Vec<bool>,
    /// Whether instruction index `i` is on a hot path: reachable without entering a `catch`
    /// handler AND able to reach a normal `*return` instruction (not a cold `athrow`-only tail).
    pub(super) is_hot: Vec<bool>,
    /// Whether instruction index `i` can reach a normal `*return` instruction (`false` = cold
    /// `athrow`-only error tail that can never return normally).
    pub(super) reaches_return: Vec<bool>,
    /// For a conditional branch immediately preceded by a constant-folded `getstatic` with no
    /// other incoming CFG edges, `Some(true)` means always taken and `Some(false)` means always
    /// fallthrough.
    pub(super) folded_branch: Vec<Option<bool>>,
    /// Map from bytecode offset `bci` to instruction index for fast reachability lookup.
    pc_to_idx: AHashMap<usize, usize>,
    /// Count of reachable instructions (`reachable[i] == true`).
    pub(super) live_insns: usize,
    /// Count of hot instructions (`is_hot[i] == true`).
    pub(super) hot_insns: usize,
    /// Whether at least one reachable normal `*return` instruction exists.
    pub(super) has_reachable_return: bool,
}

impl BytecodeAnalysis {
    #[inline]
    pub(super) fn is_pc_reachable(&self, pc: usize) -> bool {
        self.pc_to_idx
            .get(&pc)
            .is_some_and(|&idx| self.reachable[idx])
    }
}

fn has_fallthrough(ins: &Instruction) -> bool {
    !matches!(
        ins,
        Instruction::Goto(_)
            | Instruction::Goto_w(_)
            | Instruction::Tableswitch { .. }
            | Instruction::Lookupswitch { .. }
            | Instruction::Ret(_)
            | Instruction::Ret_w(_)
            | Instruction::Return
            | Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn
            | Instruction::Athrow
    )
}

fn is_normal_return(ins: &Instruction) -> bool {
    matches!(
        ins,
        Instruction::Return
            | Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn
    )
}

fn eval_const_zero_branch(ins: &Instruction, bits: u64) -> Option<(i32, bool)> {
    let val = bits as i32;
    match *ins {
        Instruction::Ifeq(off) => Some((i32::from(off), val == 0)),
        Instruction::Ifne(off) => Some((i32::from(off), val != 0)),
        Instruction::Iflt(off) => Some((i32::from(off), val < 0)),
        Instruction::Ifge(off) => Some((i32::from(off), val >= 0)),
        Instruction::Ifgt(off) => Some((i32::from(off), val > 0)),
        Instruction::Ifle(off) => Some((i32::from(off), val <= 0)),
        _ => None,
    }
}

pub(super) fn analyze_bytecode(
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    declaring_class_ptr: usize,
    inliner: &dyn InlineProvider,
    prune_dead_branches: bool,
) -> BytecodeAnalysis {
    analyze_bytecode_from(
        instructions,
        exception_table,
        declaring_class_ptr,
        inliner,
        prune_dead_branches,
        0,
    )
}

pub(super) fn analyze_bytecode_from(
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    declaring_class_ptr: usize,
    inliner: &dyn InlineProvider,
    prune_dead_branches: bool,
    entry_bci: usize,
) -> BytecodeAnalysis {
    let n = instructions.len();
    let mut pc_to_idx: AHashMap<usize, usize> = AHashMap::with_capacity(n);
    let mut idx_to_pc: Vec<usize> = Vec::with_capacity(n);
    for (idx, (bci, _)) in Instruction::with_offsets(instructions).enumerate() {
        pc_to_idx.insert(bci, idx);
        idx_to_pc.push(bci);
    }

    let mut incoming_targets: AHashSet<usize> = AHashSet::default();
    incoming_targets.insert(0);
    incoming_targets.insert(entry_bci);
    for (idx, ins) in instructions.iter().enumerate() {
        let bci = idx_to_pc[idx];
        for off in ins.branch_offsets() {
            if let Ok(target_pc) = usize::try_from(bci as i64 + i64::from(off)) {
                incoming_targets.insert(target_pc);
            }
        }
    }
    for entry in exception_table {
        incoming_targets.insert(usize::from(entry.handler_pc));
    }

    let mut folded_branch: Vec<Option<bool>> = vec![None; n];
    let mut is_const_getstatic: Vec<bool> = vec![false; n];
    if prune_dead_branches {
        let mut prev_const_bits: Option<u64> = None;
        for (idx, ins) in instructions.iter().enumerate() {
            if let Some(bits) = prev_const_bits
                && !incoming_targets.contains(&idx_to_pc[idx])
                && let Some((_, taken)) = eval_const_zero_branch(ins, bits)
            {
                folded_branch[idx] = Some(taken);
            }
            prev_const_bits = if let Instruction::Getstatic(cp_idx) = *ins
                && let Some(resolved) = inliner.resolve_static_field(declaring_class_ptr, cp_idx)
                && let Some(bits) = resolved.constant_bits
            {
                is_const_getstatic[idx] = true;
                Some(bits)
            } else {
                None
            };
        }
    }

    // Build per-instruction normal CFG successors (after constant-branch folding).
    let mut normal_succs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, ins) in instructions.iter().enumerate() {
        let bci = idx_to_pc[idx];
        if let Some(taken) = folded_branch[idx] {
            if taken {
                if let Some(off) = ins.branch_offsets().next()
                    && let Ok(target_pc) = usize::try_from(bci as i64 + i64::from(off))
                    && let Some(&t_idx) = pc_to_idx.get(&target_pc)
                {
                    normal_succs[idx].push(t_idx);
                }
            } else if idx + 1 < n {
                normal_succs[idx].push(idx + 1);
            }
            continue;
        }
        for off in ins.branch_offsets() {
            if let Ok(target_pc) = usize::try_from(bci as i64 + i64::from(off))
                && let Some(&t_idx) = pc_to_idx.get(&target_pc)
                && !normal_succs[idx].contains(&t_idx)
            {
                normal_succs[idx].push(t_idx);
            }
        }
        if has_fallthrough(ins) && idx + 1 < n && !normal_succs[idx].contains(&(idx + 1)) {
            normal_succs[idx].push(idx + 1);
        }
    }

    // Pass 1: reachability WITHOUT exception-handler edges (identifies normal non-catch paths).
    let entry_idx = pc_to_idx.get(&entry_bci).copied().unwrap_or(0);
    let mut reachable_normal = vec![false; n];
    if n > 0 && entry_idx < n {
        let mut stack = vec![entry_idx];
        reachable_normal[entry_idx] = true;
        while let Some(idx) = stack.pop() {
            for &succ in &normal_succs[idx] {
                if !reachable_normal[succ] {
                    reachable_normal[succ] = true;
                    stack.push(succ);
                }
            }
        }
    }

    // Pass 2: full reachability INCLUDING exception-handler edges from reachable throwing insns.
    let mut reachable = reachable_normal.clone();
    if !exception_table.is_empty() && n > 0 {
        let mut stack: Vec<usize> = (0..n).filter(|&i| reachable[i]).collect();
        while let Some(idx) = stack.pop() {
            for &succ in &normal_succs[idx] {
                if !reachable[succ] {
                    reachable[succ] = true;
                    stack.push(succ);
                }
            }
            if !is_const_getstatic[idx]
                && let Ok(bci_u16) = u16::try_from(idx_to_pc[idx])
            {
                for entry in exception_table {
                    if entry.range_pc.contains(&bci_u16)
                        && let Some(&h_idx) = pc_to_idx.get(&usize::from(entry.handler_pc))
                        && !reachable[h_idx]
                    {
                        reachable[h_idx] = true;
                        stack.push(h_idx);
                    }
                }
            }
        }
    }

    // Pass 3: backward fixpoint identifying instructions that can reach a normal `*return`
    // (excludes cold uncaught `athrow`-only tails such as bounds/limit/precondition failures).
    let mut reaches_return = vec![false; n];
    let mut has_reachable_return = false;
    for (idx, ins) in instructions.iter().enumerate() {
        if reachable[idx] && is_normal_return(ins) {
            reaches_return[idx] = true;
            has_reachable_return = true;
        }
    }
    if has_reachable_return {
        let mut changed = true;
        while changed {
            changed = false;
            for idx in (0..n).rev() {
                if !reachable[idx] || reaches_return[idx] {
                    continue;
                }
                let mut can_ret = normal_succs[idx].iter().any(|&s| reaches_return[s]);
                if !can_ret
                    && !exception_table.is_empty()
                    && !is_const_getstatic[idx]
                    && let Ok(bci_u16) = u16::try_from(idx_to_pc[idx])
                {
                    can_ret = exception_table.iter().any(|entry| {
                        entry.range_pc.contains(&bci_u16)
                            && pc_to_idx
                                .get(&usize::from(entry.handler_pc))
                                .is_some_and(|&h| reaches_return[h])
                    });
                }
                if can_ret {
                    reaches_return[idx] = true;
                    changed = true;
                }
            }
        }
    }

    let mut is_hot = vec![false; n];
    let mut live_insns = 0usize;
    let mut hot_insns = 0usize;
    for i in 0..n {
        if reachable[i] {
            live_insns += 1;
            if reachable_normal[i] && reaches_return[i] {
                is_hot[i] = true;
                hot_insns += 1;
            }
        }
    }

    BytecodeAnalysis {
        reachable,
        is_hot,
        reaches_return,
        folded_branch,
        pc_to_idx,
        live_insns,
        hot_insns,
        has_reachable_return,
    }
}

/// Collects all local variable slots written by any `*store*` or `iinc` instruction in
/// `instructions`. Parameter slots absent from this set are read-only for the entire method and
/// can be bound as immutable Cranelift SSA values without unsealed-block phi nodes.
pub(super) fn written_local_slots(instructions: &[Instruction]) -> AHashSet<usize> {
    let mut written = AHashSet::default();
    for ins in instructions {
        match *ins {
            Instruction::Istore(i)
            | Instruction::Fstore(i)
            | Instruction::Astore(i)
            | Instruction::Iinc(i, _) => {
                written.insert(usize::from(i));
            }
            Instruction::Istore_w(i)
            | Instruction::Fstore_w(i)
            | Instruction::Astore_w(i)
            | Instruction::Iinc_w(i, _) => {
                written.insert(usize::from(i));
            }
            Instruction::Lstore(i) | Instruction::Dstore(i) => {
                let idx = usize::from(i);
                written.insert(idx);
                written.insert(idx + 1);
            }
            Instruction::Lstore_w(i) | Instruction::Dstore_w(i) => {
                let idx = usize::from(i);
                written.insert(idx);
                written.insert(idx + 1);
            }
            Instruction::Istore_0 | Instruction::Fstore_0 | Instruction::Astore_0 => {
                written.insert(0);
            }
            Instruction::Istore_1 | Instruction::Fstore_1 | Instruction::Astore_1 => {
                written.insert(1);
            }
            Instruction::Istore_2 | Instruction::Fstore_2 | Instruction::Astore_2 => {
                written.insert(2);
            }
            Instruction::Istore_3 | Instruction::Fstore_3 | Instruction::Astore_3 => {
                written.insert(3);
            }
            Instruction::Lstore_0 | Instruction::Dstore_0 => {
                written.insert(0);
                written.insert(1);
            }
            Instruction::Lstore_1 | Instruction::Dstore_1 => {
                written.insert(1);
                written.insert(2);
            }
            Instruction::Lstore_2 | Instruction::Dstore_2 => {
                written.insert(2);
                written.insert(3);
            }
            Instruction::Lstore_3 | Instruction::Dstore_3 => {
                written.insert(3);
                written.insert(4);
            }
            _ => {}
        }
    }
    written
}

/// Returns `true` if any bytecode branch or exception handler targets `bci == 0`.
pub(super) fn has_branch_to_zero(
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
) -> bool {
    if exception_table.iter().any(|e| e.handler_pc == 0) {
        return true;
    }
    for (bci, ins) in Instruction::with_offsets(instructions) {
        for off in ins.branch_offsets() {
            if bci as i64 + i64::from(off) == 0 {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if a callee is a tiny, pure leaf accessor (e.g. `return this.x;`, synthetic
/// `access$000`, `getX86Count`) whose inlined machine code is smaller than a `CallIc` dispatch.
fn is_trivial_accessor(
    callee_code: &[Instruction],
    callee_exc_table: &[ExceptionTableEntry],
    callee_analysis: &BytecodeAnalysis,
) -> bool {
    callee_exc_table.is_empty()
        && callee_analysis.has_reachable_return
        && callee_analysis.hot_insns <= 8
        && callee_analysis.live_insns <= 12
        && !callee_code.iter().any(|ins| {
            matches!(
                ins,
                Instruction::Monitorenter
                    | Instruction::Monitorexit
                    | Instruction::New(_)
                    | Instruction::Newarray(_)
                    | Instruction::Anewarray(_)
                    | Instruction::Multianewarray(_, _)
                    | Instruction::Invokedynamic(_)
                    | Instruction::Invokevirtual(_)
                    | Instruction::Invokespecial(_)
                    | Instruction::Invokestatic(_)
                    | Instruction::Invokeinterface(_, _)
            ) || ins.branch_offsets().any(|off| off <= 0)
        })
}

fn extract_inline_code(method: &Method) -> Option<(&[Instruction], &[ExceptionTableEntry])> {
    method.attributes.iter().find_map(|attr| {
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
    })
}

fn return_matches_instruction(ret_type: Option<&FieldType>, next: &Instruction) -> bool {
    match ret_type {
        None => matches!(next, Instruction::Return),
        Some(FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        )) => matches!(next, Instruction::Ireturn),
        Some(FieldType::Base(BaseType::Long)) => matches!(next, Instruction::Lreturn),
        Some(FieldType::Base(BaseType::Float)) => matches!(next, Instruction::Freturn),
        Some(FieldType::Base(BaseType::Double)) => matches!(next, Instruction::Dreturn),
        Some(FieldType::Object(_) | FieldType::Array(_)) => matches!(next, Instruction::Areturn),
    }
}

/// Returns `true` if `target` is a provably non-overridable direct recursive call to `method`
/// within `class_file` (static, private, final method, or method on a final class).
fn is_direct_self_call(class_file: &ClassFile<'_>, method: &Method, target: CallTarget) -> bool {
    let pool = &class_file.constant_pool;
    let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);
    let is_private = method.access_flags.contains(MethodAccessFlags::PRIVATE);
    let is_final_dispatch = is_private
        || method.access_flags.contains(MethodAccessFlags::FINAL)
        || class_file.access_flags.contains(ClassAccessFlags::FINAL);
    let cp_idx = match target {
        CallTarget::Static(i) if is_static => i,
        CallTarget::Special(i) if !is_static && is_private => i,
        CallTarget::Virtual(i) if !is_static && is_final_dispatch => i,
        _ => return false,
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(cp_idx)
    else {
        return false;
    };
    if *class_index != class_file.this_class {
        let Ok(this_name) = class_file.class_name() else {
            return false;
        };
        let Ok(ref_name) = pool.try_get_class(*class_index) else {
            return false;
        };
        if this_name.as_bytes() != ref_name.as_bytes() {
            return false;
        }
    }
    let Ok((name_idx, desc_idx)) = pool.try_get_name_and_type(*name_and_type_index) else {
        return false;
    };
    let Ok(m_name) = pool.try_get_utf8(method.name_index) else {
        return false;
    };
    let Ok(ref_name) = pool.try_get_utf8(*name_idx) else {
        return false;
    };
    if m_name.as_bytes() != ref_name.as_bytes() {
        return false;
    }
    let Ok(m_desc) = pool.try_get_utf8(method.descriptor_index) else {
        return false;
    };
    let Ok(ref_desc) = pool.try_get_utf8(*desc_idx) else {
        return false;
    };
    m_desc.as_bytes() == ref_desc.as_bytes()
}

fn precount_speculative_call(
    state: &mut PrecountState,
    isa: CompileTarget<'_>,
    inliner: &dyn InlineProvider,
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
) -> Result<Option<usize>> {
    let is_partial_mega = inliner.is_partial_megamorphic_site(declaring_class_ptr, scope_id, bci);
    if (!state.is_tier2 && !state.is_wasm32) || depth > 4 {
        return Ok(None);
    }
    let max_targets: usize = if is_partial_mega {
        16
    } else {
        match depth {
            0 => 3,
            1 | 2 => 2,
            _ => 1,
        }
    };
    let spec_size_cap: usize = if is_partial_mega {
        56
    } else if state.is_wasm32 {
        match depth {
            0 => 110,
            1 => 76,
            2 => 56,
            3 => 36,
            _ => 24,
        }
    } else {
        match depth {
            0 => 72,
            1 => 48,
            2 => 36,
            _ => 20,
        }
    };
    let mut guarded_targets: Vec<GuardedTarget> = Vec::new();
    // Group concrete receiver `type_id`s that resolve to the exact same `(class, method)` into
    // one shared `GuardedTarget` so subclasses inheriting an identical base-class implementation
    // emit a single inlined body instead of N duplicate copies.
    let mut target_by_method: AHashMap<(usize, usize), usize> = AHashMap::default();
    let mut seen_tids: AHashSet<u32> = AHashSet::default();
    let mut spec_max_shadow: Option<usize> = None;
    let mut spec_err: Option<crate::Error> = None;
    let mut attempt_spec = |expected_tid: u32,
                            callee_cf: &ClassFile<'_>,
                            callee_method: &Method,
                            callee_class_ptr: usize,
                            callee_method_ptr: usize,
                            owner: Option<Arc<dyn Any + Send + Sync>>| {
        if spec_err.is_some() || expected_tid == 0 || !seen_tids.insert(expected_tid) {
            return;
        }
        let target_key = (callee_class_ptr, callee_method_ptr);
        if let Some(&existing_idx) = target_by_method.get(&target_key) {
            guarded_targets[existing_idx]
                .expected_type_ids
                .push(expected_tid);
            return;
        }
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
        if active_methods.get(&callee_key).copied().unwrap_or(0) > 0
            || is_sync_static
            || (state.has_monitors && callee_is_sync)
            || !FastCompiler::can_compile(callee_cf, callee_method)
        {
            return;
        }
        let Some((callee_code, callee_exc_table)) = extract_inline_code(callee_method) else {
            return;
        };
        if state.is_wasm32 && !state.is_tier2 && !callee_exc_table.is_empty() {
            return;
        }
        if callee_code
            .iter()
            .any(|i| matches!(i, Instruction::Monitorenter | Instruction::Monitorexit))
        {
            return;
        }
        let callee_analysis = analyze_bytecode(
            callee_code,
            callee_exc_table,
            callee_class_ptr,
            inliner,
            true,
        );
        // Never inline a non-trivial loop containing exception handlers into an outer method that
        // already has loops or exception handlers: keep the inner dispatch loop compact and
        // L1i-resident so it specializes independently with minimal register pressure.
        if caller_has_loops_or_handlers && !is_partial_mega && !callee_exc_table.is_empty() {
            let callee_has_loop = callee_code.iter().enumerate().any(|(i, ins)| {
                callee_analysis.reachable[i]
                    && ins.branch_offsets().any(|off| off <= 0)
                    && callee_analysis.folded_branch[i] != Some(false)
            });
            if callee_has_loop {
                return;
            }
        }
        if state.is_wasm32
            && !state.root_has_loop
            && depth >= 2
            && !callee_exc_table.is_empty()
            && callee_analysis.live_insns > 24
        {
            return;
        }
        let trivial = is_trivial_accessor(callee_code, callee_exc_table, &callee_analysis);
        let size_limit = if is_partial_mega {
            spec_size_cap
        } else {
            inline_instruction_budget(depth, state.is_tier2, state.is_wasm32).min(spec_size_cap)
        };
        let insn_charge = if trivial {
            1
        } else {
            callee_analysis.hot_insns
        };
        let total_cap = if trivial {
            state.max_total_inline_instructions + 64
        } else {
            state.max_total_inline_instructions
        };
        let max_live_insns = if state.is_wasm32 && !state.is_tier2 {
            64
        } else {
            320
        };
        if !callee_analysis.has_reachable_return
            || callee_analysis.live_insns > max_live_insns
            || (!trivial && callee_analysis.hot_insns > size_limit)
            || state.total_inlined_instructions + insn_charge > total_cap
        {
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
        *active_methods.entry(callee_key).or_insert(0) += 1;
        // For Top-K partial megamorphic inlining, give each inlined case 2 levels of compact
        // single-call helper inlining (e.g. `Processor.zf() -> getZeroFlag`) while preventing
        // multi-call wrappers from expanding inside the N-way `br_table`.
        let child_depth = if is_partial_mega {
            state.max_inline_depth.saturating_sub(2).max(depth + 1)
        } else {
            depth + 1
        };
        let saved_in_partial_mega = state.in_partial_mega;
        if is_partial_mega {
            state.in_partial_mega = true;
        }
        let res = precount_method(
            state,
            isa,
            inliner,
            active_methods,
            child_scope_id,
            child_inline_frame_id,
            child_depth,
            child_budget,
            callee_cf,
            callee_method,
            callee_class_ptr,
            false,
            false,
            Some(callee_analysis),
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
        match res {
            Ok(child_shadow) if child_shadow.saturating_add(extra_sync_roots) <= child_budget => {
                let idx = guarded_targets.len();
                guarded_targets.push(GuardedTarget {
                    expected_type_ids: vec![expected_tid],
                    child_scope_id,
                    child_inline_frame_id,
                });
                target_by_method.insert(target_key, idx);
                if let Some(o) = owner {
                    state.retained_owners.push(o);
                }
                let total_s = child_shadow.saturating_add(extra_sync_roots);
                spec_max_shadow = Some(spec_max_shadow.map_or(total_s, |prev| prev.max(total_s)));
            }
            Ok(_) => {
                state.inline_frames.truncate(saved_inline_frames);
                state.total_inlined_instructions = saved_inlined_insns;
            }
            Err(err) => {
                state.inline_frames.truncate(saved_inline_frames);
                state.total_inlined_instructions = saved_inlined_insns;
                spec_err = Some(err);
            }
        }
    };
    let _ = inliner.with_speculative_callees(
        declaring_class_ptr,
        scope_id,
        bci,
        kind_code,
        cp_idx,
        &mut attempt_spec,
    );
    if let Some(err) = spec_err {
        return Err(err);
    }
    if !guarded_targets.is_empty() {
        state.inline_plan.insert(
            (scope_id, bci),
            InlinePlanEntry::Guarded {
                targets: guarded_targets,
            },
        );
    }
    Ok(spec_max_shadow)
}

fn precount_method(
    state: &mut PrecountState,
    isa: CompileTarget<'_>,
    inliner: &dyn InlineProvider,
    active_methods: &mut AHashMap<(usize, usize), usize>,
    scope_id: usize,
    parent_inline_frame_id: u32,
    depth: usize,
    remaining_shadow_budget: usize,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    allow_tce: bool,
    parent_in_entry_block: bool,
    precomputed_analysis: Option<BytecodeAnalysis>,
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
            }
            Instruction::Ldc(idx) => {
                if !matches!(
                    constant_pool.try_get(u16::from(*idx))?,
                    Constant::Integer(_)
                        | Constant::Float(_)
                        | Constant::Long(_)
                        | Constant::Double(_)
                ) {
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
                ) {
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
                    let is_vector_inline = crate::fast::simd::supports_simd_128(isa)
                        && crate::fast::simd::classify_vector_inline_op(
                            constant_pool,
                            target,
                            isa.has_native_fma(),
                        )
                        .is_some();
                    let inlined_shadow = if !is_vector_inline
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
                                           owner: Option<Arc<dyn Any + Send + Sync>>| {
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
                                && depth == 0
                                && callee_kind == InlineCalleeKind::Direct
                                && !callee_is_sync;
                            if (active_count > 0 && !self_rec_allowed)
                                || is_sync_static
                                || (is_sync && callee_is_sync)
                                || !FastCompiler::can_compile(callee_cf, callee_method)
                            {
                                return;
                            }
                            let Some((callee_code, callee_exc_table)) =
                                extract_inline_code(callee_method)
                            else {
                                return;
                            };
                            if state.is_wasm32 && !state.is_tier2 && !callee_exc_table.is_empty() {
                                return;
                            }
                            if callee_code.iter().any(|i| {
                                matches!(i, Instruction::Monitorenter | Instruction::Monitorexit)
                            }) {
                                return;
                            }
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
                            if caller_has_loops_or_handlers
                                && callee_has_loop
                                && (!callee_exc_table.is_empty()
                                    || callee_analysis.hot_insns >= 20)
                            {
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
                                return;
                            }
                            if state.is_wasm32
                                && !state.root_has_loop
                                && depth >= 2
                                && !callee_exc_table.is_empty()
                                && callee_analysis.live_insns > 24
                            {
                                return;
                            }
                            let trivial = is_trivial_accessor(
                                callee_code,
                                callee_exc_table,
                                &callee_analysis,
                            );
                            if !trivial
                                && depth >= 1
                                && callee_analysis.hot_insns > 12
                                && repeated_call_counts.get(&cp_idx).copied().unwrap_or(0) >= 3
                            {
                                return;
                            }
                            if !trivial && depth >= state.max_inline_depth {
                                return;
                            }
                            // Inside N-way partial-mega `br_table` targets, never inline a
                            // non-trivial wrapper that contains 2+ hot non-intrinsic calls (e.g.
                            // `Pointer.get32` calling `get` + `Segment.getDoubleWord`), since
                            // splitting 1 call into 2 uninlined calls is strictly worse than calling
                            // the optimized leaf wrapper.
                            if !trivial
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
                                                )
                                                .is_none()
                                            })
                                    })
                                    .count()
                                    >= 2
                            {
                                return;
                            }
                            let size_limit = if self_rec_allowed {
                                48
                            } else {
                                inline_instruction_budget(depth, state.is_tier2, state.is_wasm32)
                            };
                            let insn_charge = if trivial {
                                1
                            } else {
                                callee_analysis.hot_insns
                            };
                            let total_cap = if trivial {
                                state.max_total_inline_instructions + 64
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
                            // Tiny non-synchronized delegation wrappers (<= 8 hot instructions, no
                            // exception handlers, non-recursive) do not consume an inline depth
                            // level so multi-layer OOP forwarding chains still reach leaf logic.
                            // On `wasm32`, reserve the bonus for Tier-2+ and bound loop-free
                            // callers to `depth < 2` so deep try/catch callees are not duplicated
                            // across dozens of loop-free wrappers.
                            let child_depth = if !self_rec_allowed
                                && (!state.is_wasm32
                                    || (state.is_tier2 && (state.root_has_loop || depth < 2)))
                                && !callee_is_sync
                                && callee_analysis.hot_insns <= 8
                                && callee_exc_table.is_empty()
                                && active_methods.len() < 12
                            {
                                depth
                            } else {
                                depth + 1
                            };
                            *active_methods.entry(callee_key).or_insert(0) += 1;
                            let res = precount_method(
                                state,
                                isa,
                                inliner,
                                active_methods,
                                child_scope_id,
                                child_inline_frame_id,
                                child_depth,
                                child_budget,
                                callee_cf,
                                callee_method,
                                callee_class_ptr,
                                false,
                                in_entry_block,
                                Some(callee_analysis),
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
                                }
                                Err(err) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                    state.total_inlined_instructions = saved_inlined_insns;
                                    attempt_res = Err(err);
                                }
                            }
                        };
                        let found_uncond = inliner.with_inline_callee(
                            declaring_class_ptr,
                            kind_code,
                            cp_idx,
                            &mut attempt,
                        );
                        let uncond_shadow = attempt_res?;
                        if found_uncond && uncond_shadow.is_some() {
                            uncond_shadow
                        } else if !found_uncond
                            && depth < state.max_inline_depth
                            && matches!(
                                target,
                                CallTarget::Virtual(_) | CallTarget::Interface(_, _)
                            )
                        {
                            precount_speculative_call(
                                state,
                                isa,
                                inliner,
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
                    let is_inlined = plan_entry.is_some();
                    if !is_direct_inlined {
                        // Only `athrow`-only tails (`!reaches_return`) lower directly to
                        // `emit_slow_invoke` with a null `CallIc`; recoverable `catch` handlers
                        // keep full `CallIc` slots (with cold block layout) so TLB/cache misses
                        // dispatch natively without trapping to async `jit_fast_invoke_slow`.
                        if analysis.reaches_return[ins_idx] {
                            state.call_count += 1;
                            if is_hot && !is_inlined {
                                state.hot_call_count += 1;
                                if in_entry_block {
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

#[cfg(not(target_family = "wasm"))]
fn build_isa_flags(is_x86_64: bool) -> Result<Flags> {
    let mut flag_builder = settings::builder();
    let settings = [
        ("opt_level", "speed"),
        ("enable_verifier", ENABLE_VERIFIER),
        ("enable_probestack", "true"),
        ("probestack_strategy", "inline"),
        // Match `JITBuilder::with_flags`: prevent short-range colocated libcall relocations
        // (required on AArch64 and under Windows high-entropy ASLR).
        ("use_colocated_libcalls", "false"),
        // Match `JITBuilder::with_flags`: enable PIC on x86_64 so external symbol addresses use
        // GOT-relative loads (relaxed by `CompiledBlob::perform_relocations`) rather than ±2 GiB
        // RIP-relative relocations that panic under Windows high-entropy ASLR. `cranelift-jit`
        // only supports `is_pic = true` on x86_64.
        ("is_pic", if is_x86_64 { "true" } else { "false" }),
    ];
    for (name, value) in &settings {
        if flag_builder.set(name, value).is_err() {
            return Err(InternalError(
                ["unable to set jit compiler flag '", name, "'='", value, "'"].concat(),
            ));
        }
    }
    Ok(Flags::new(flag_builder))
}

pub(crate) struct BuiltFastIr {
    pub(crate) signature: Signature,
    pub(crate) module_ctx: codegen::Context,
    pub(crate) arg_kinds: Vec<FastValueKind>,
    pub(crate) return_kind: FastValueKind,
    pub(crate) ic_table: Arc<FastIcTable>,
}

#[cfg(not(target_family = "wasm"))]
struct CompiledFastIr {
    signature: Signature,
    module_ctx: codegen::Context,
    alignment: u64,
    code_bytes: usize,
    arg_kinds: Vec<FastValueKind>,
    return_kind: FastValueKind,
    ic_table: Arc<FastIcTable>,
}

/// Computes the call-depth budget units charged per activation of a compiled method based on its
/// native stack-slot footprint.
///
/// Methods with small stack slots cost 1 unit (preserving the full [`MAX_FAST_CALL_DEPTH`] = 1536
/// recursion depth). Methods with large shadow root buffers or wide call-argument buffers charge
/// 1 extra unit per 2 KiB of stack slots so unbounded recursion throws `StackOverflowError` well
/// before exhausting native or browser WebAssembly stacks.
#[must_use]
fn frame_depth_cost(shadow_capacity: usize, max_call_args: usize) -> u32 {
    let frame_slot_bytes = usize::try_from(FastShadowFrame::SIZE).unwrap_or(0)
        + shadow_capacity.saturating_mul(8)
        + max_call_args.saturating_mul(8);
    u32::try_from(1 + (frame_slot_bytes / 2048))
        .unwrap_or(MAX_FAST_CALL_DEPTH)
        .min(MAX_FAST_CALL_DEPTH)
}

impl FastCompiler {
    /// Creates a new native [`FastCompiler`] for the host ISA.
    ///
    /// Enables inline stack probing (`enable_probestack = true`, `probestack_strategy = inline`),
    /// disables colocated libcalls (`use_colocated_libcalls = false`), and enables `is_pic = true`
    /// on `x86_64` so JIT code probes Windows guard pages safely without requiring `__chkstk` and
    /// relocates safely across high-entropy ASLR address spaces.
    ///
    /// # Errors
    /// Returns an error if the host ISA is unsupported or Cranelift flag setup fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn new() -> Result<Self> {
        static HOST_TARGET_ISA: std::sync::OnceLock<Arc<dyn TargetIsa>> =
            std::sync::OnceLock::new();
        let target_isa = if let Some(isa) = HOST_TARGET_ISA.get() {
            Arc::clone(isa)
        } else {
            let isa_builder = cranelift::native::builder().map_err(UnsupportedTargetISA)?;
            let flags = build_isa_flags(cfg!(target_arch = "x86_64"))?;
            let target_isa = isa_builder.finish(flags)?;
            if !matches!(target_isa.name(), "x64" | "aarch64" | "riscv64") {
                return Err(UnsupportedTargetISA(
                    "fast JIT compilation is only supported on x64, aarch64, and riscv64",
                ));
            }
            Arc::clone(HOST_TARGET_ISA.get_or_init(|| target_isa))
        };
        Ok(Self {
            target_isa,
            arena_slot: Arc::new(Mutex::new(None)),
            stats: Arc::new(ArenaStats::default()),
        })
    }

    /// Creates a new WebAssembly [`FastCompiler`] backed by `wasm_host`.
    ///
    /// # Errors
    /// Returns an error if Wasm ISA setup fails.
    #[cfg(target_family = "wasm")]
    pub fn with_wasm_host(wasm_host: Arc<dyn crate::fast::abi::WasmJitHost>) -> Result<Self> {
        let tier1_target = Wasm32Target::for_tier(false)?;
        let tier2_target = Wasm32Target::for_tier(true)?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Wasm32(&tier1_target))?;
        Ok(Self {
            wasm_host,
            tier1_target,
            tier2_target,
            helper_decls,
            stats: Arc::new(crate::fast::arena::ArenaStats::default()),
        })
    }

    #[cfg(target_family = "wasm")]
    fn wasm_helper_slot_map(
        &self,
        helper_symbols: &[(&str, *const u8)],
    ) -> AHashMap<&'static str, u32> {
        let mut slots = build_helper_slot_map(
            &self.helper_decls,
            helper_symbols
                .iter()
                .map(|&(name, ptr)| (name, ptr as usize as u32)),
        );
        slots
            .entry(symbols::FREM)
            .or_insert(jit_frem as *const () as usize as u32);
        slots
            .entry(symbols::DREM)
            .or_insert(jit_drem as *const () as usize as u32);
        slots
            .entry(symbols::SIN)
            .or_insert(jit_sin as *const () as usize as u32);
        slots
            .entry(symbols::COS)
            .or_insert(jit_cos as *const () as usize as u32);
        slots
    }

    #[cfg(not(target_family = "wasm"))]
    fn get_or_init_arena(
        &self,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<Arc<SharedJitArena>> {
        let mut slot = self
            .arena_slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = slot.as_ref() {
            if existing.matches_symbols(helper_symbols) {
                return Ok(Arc::clone(existing));
            }
            // Fallback for callers that reuse a single `FastCompiler` with different mock helper
            // symbol pointers (e.g. unit tests); keep the primary shared arena intact.
            return Ok(Arc::new(SharedJitArena::new(
                &self.target_isa,
                helper_symbols,
                Arc::clone(&self.stats),
            )?));
        }
        let arena = Arc::new(SharedJitArena::new(
            &self.target_isa,
            helper_symbols,
            Arc::clone(&self.stats),
        )?);
        *slot = Some(Arc::clone(&arena));
        Ok(arena)
    }

    /// Returns the first reason `method` is ineligible for fast JIT compilation, or `None` if it
    /// is eligible.
    #[must_use]
    pub fn rejection_in(
        class_file: &ClassFile<'_>,
        method: &Method,
    ) -> Option<crate::CompilationRejection> {
        crate::rejection_in(class_file, method)
    }

    /// Returns `true` if `method` is eligible for production flat-heap native compilation.
    #[must_use]
    pub fn can_compile(class_file: &ClassFile<'_>, method: &Method) -> bool {
        Self::rejection_in(class_file, method).is_none()
    }

    /// Returns `true` if `method` contains at least one backward branch (loop).
    #[must_use]
    pub fn has_loop(method: &Method) -> bool {
        method.attributes.iter().any(|attr| {
            if let Attribute::Code { code, .. } = attr {
                code.iter()
                    .any(|ins| ins.branch_offsets().any(|offset| offset <= 0))
            } else {
                false
            }
        })
    }

    /// Compiles `method` into a flat-heap [`FastFunction`] with inline TLAB/barrier/IC fast paths.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    pub fn compile(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_with_inliner(
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            helper_symbols,
            &NoInline,
        )
    }

    /// Compiles `method` into a flat-heap [`FastFunction`], recursively inlining eligible hot
    /// callees supplied by `inliner` up to `MAX_INLINE_DEPTH`.
    ///
    /// IR lowering, verification, and Cranelift machine-code generation run completely lock-free;
    /// the shared `SharedJitArena` mutex is acquired only briefly to publish and finalize the
    /// emitted machine code into executable arena pages.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_with_inliner(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let arena = self.get_or_init_arena(helper_symbols)?;
        let compiled = compile_to_ir_and_code(
            self.target_isa.as_ref(),
            arena.helper_decls(),
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
        )?;
        let compiled_code = compiled
            .module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError("missing compiled code buffer".to_owned()))?;
        let code = arena.publish_compiled_function(
            &compiled.signature,
            &compiled.module_ctx.func,
            compiled.alignment,
            compiled_code.code_buffer(),
            compiled_code.buffer.relocs(),
        )?;

        let tier = if inliner.is_mega_specialized() {
            if inliner.mega_profile_threshold().is_none() {
                4
            } else {
                3
            }
        } else if inliner.is_tier2() {
            2
        } else {
            1
        };
        Ok(FastFunction::new(
            code,
            compiled.code_bytes,
            compiled.arg_kinds,
            compiled.return_kind,
            compiled.ic_table,
            arena,
        )
        .with_tier(tier))
    }

    /// Compiles `method` into a live WebAssembly [`FastFunction`] via the configured
    /// [`WasmJitHost`](crate::fast::abi::WasmJitHost).
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported, Wasm lowering fails, or host
    /// module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_with_inliner(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let is_tier2 = inliner.is_tier2();
        // Run Cranelift's target-independent `egraph_pass` (`OptLevel::Speed`: GVN, LICM, CSE,
        // constant folding, algebraic simplification) on both Tier-1 and Tier-2, matching native
        // 64-bit `FastCompiler::new()`, because hot callees cached in `CallIc` execute their
        // initial compiled module directly via `call_indirect`.
        let wasm_target = &self.tier2_target;
        let mut built = build_fast_ir(
            CompileTarget::Wasm32(wasm_target),
            &self.helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
        )?;
        let helper_slots = self.wasm_helper_slot_map(helper_symbols);
        let wasm_bytes = compile_clif_to_wasm(
            &mut built.module_ctx,
            wasm_target,
            &self.helper_decls,
            &helper_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let table_slot = self
            .wasm_host
            .compile_module(&wasm_bytes)
            .map_err(InternalError)?;
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        let tier = if inliner.is_mega_specialized() {
            if inliner.mega_profile_threshold().is_none() {
                4
            } else {
                3
            }
        } else if is_tier2 {
            2
        } else {
            1
        };
        Ok(FastFunction::new_wasm(
            table_slot,
            wasm_bytes.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
            Arc::clone(&self.wasm_host),
        )
        .with_tier(tier))
    }

    /// Compiles `method` into standalone WebAssembly binary bytes (`.wasm`) without requiring a
    /// live `wasm32` runtime.
    ///
    /// Available on all targets so native unit/integration tests can cross-compile JVM bytecode
    /// to WebAssembly, validate it with `wasmparser`, and execute it inside `wasmtime`.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Wasm lowering fails.
    pub fn compile_wasm_bytes_with_inliner(
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_slots: &[(&str, u32)],
        inliner: &dyn InlineProvider,
        enable_exc_tag: bool,
    ) -> Result<CompiledWasmModule> {
        let is_tier2 = inliner.is_tier2();
        let wasm_target = Wasm32Target::for_tier(is_tier2)?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Wasm32(&wasm_target))?;
        let mut built = build_fast_ir(
            CompileTarget::Wasm32(&wasm_target),
            &helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            None,
        )?;
        let slot_map = build_helper_slot_map(&helper_decls, helper_slots.iter().copied());
        let wasm_bytes = compile_clif_to_wasm(
            &mut built.module_ctx,
            &wasm_target,
            &helper_decls,
            &slot_map,
            WasmEmitOptions { enable_exc_tag },
        )?;
        Ok(CompiledWasmModule {
            wasm_bytes,
            arg_kinds: built.arg_kinds,
            return_kind: built.return_kind,
            ic_table: built.ic_table,
            tier: if is_tier2 { 2 } else { 1 },
        })
    }

    /// Compiles an OSR entry point into standalone WebAssembly binary bytes (`.wasm`).
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is invalid or Wasm lowering fails.
    pub fn compile_wasm_osr_bytes(
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        osr_bci: usize,
        local_kinds: &[FastValueKind],
        heap: FlatHeapAbi,
        helper_slots: &[(&str, u32)],
        inliner: &dyn InlineProvider,
        enable_exc_tag: bool,
    ) -> Result<CompiledWasmModule> {
        let is_tier2 = inliner.is_tier2();
        let wasm_target = Wasm32Target::for_tier(is_tier2)?;
        let helper_decls = HelperDecls::for_target(CompileTarget::Wasm32(&wasm_target))?;
        let mut built = build_fast_ir(
            CompileTarget::Wasm32(&wasm_target),
            &helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            Some((osr_bci, local_kinds)),
        )?;
        let slot_map = build_helper_slot_map(&helper_decls, helper_slots.iter().copied());
        let wasm_bytes = compile_clif_to_wasm(
            &mut built.module_ctx,
            &wasm_target,
            &helper_decls,
            &slot_map,
            WasmEmitOptions { enable_exc_tag },
        )?;
        Ok(CompiledWasmModule {
            wasm_bytes,
            arg_kinds: built.arg_kinds,
            return_kind: built.return_kind,
            ic_table: built.ic_table,
            tier: if is_tier2 { 2 } else { 1 },
        })
    }

    /// Compiles a sync-intrinsic trampoline into standalone WebAssembly binary bytes (`.wasm`).
    ///
    /// # Errors
    /// Returns an error if IR verification or Wasm lowering fails.
    pub fn compile_wasm_sync_intrinsic_trampoline_bytes(
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_slots: &[(&str, u32)],
        enable_exc_tag: bool,
    ) -> Result<CompiledWasmModule> {
        let wasm_target = Wasm32Target::for_tier(false)?;
        let target = CompileTarget::Wasm32(&wasm_target);
        let helper_decls = HelperDecls::for_target(target)?;
        let (_signature, mut module_ctx) =
            build_sync_intrinsic_trampoline_ir(target, &helper_decls, arg_kinds.len(), desc_ptr)?;
        let slot_map = build_helper_slot_map(&helper_decls, helper_slots.iter().copied());
        let wasm_bytes = compile_clif_to_wasm(
            &mut module_ctx,
            &wasm_target,
            &helper_decls,
            &slot_map,
            WasmEmitOptions { enable_exc_tag },
        )?;
        let ic_table = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        ic_table.retain_owner(owner);
        Ok(CompiledWasmModule {
            wasm_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            tier: 1,
        })
    }

    /// Compiles an On-Stack Replacement (OSR) loop-header entry point for `method` starting at
    /// bytecode offset `osr_bci` (which must have an empty JVM operand stack).
    ///
    /// The compiled function takes `(ctx: *mut FastJitContext, locals_ptr: *const u64) -> u64`,
    /// loads all live JVM local slots from `locals_ptr` according to `local_kinds`, jumps directly
    /// into `osr_bci`, and returns the method's final return value (or records any pending exception).
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is not a valid empty-stack block header, `method` is
    /// synchronized/unsupported, or Cranelift compilation fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_osr(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        osr_bci: usize,
        local_kinds: &[FastValueKind],
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let arena = self.get_or_init_arena(helper_symbols)?;
        let compiled = compile_to_ir_and_code(
            self.target_isa.as_ref(),
            arena.helper_decls(),
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            Some((osr_bci, local_kinds)),
        )?;
        let compiled_code = compiled
            .module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError("missing compiled OSR code buffer".to_owned()))?;
        let code = arena.publish_compiled_function(
            &compiled.signature,
            &compiled.module_ctx.func,
            compiled.alignment,
            compiled_code.code_buffer(),
            compiled_code.buffer.relocs(),
        )?;

        Ok(FastFunction::new(
            code,
            compiled.code_bytes,
            compiled.arg_kinds,
            compiled.return_kind,
            compiled.ic_table,
            arena,
        ))
    }

    /// Compiles an On-Stack Replacement (OSR) loop-header entry point for `method` starting at
    /// bytecode offset `osr_bci` into a live WebAssembly [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if `osr_bci` is invalid, Wasm lowering fails, or host module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_osr(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        osr_bci: usize,
        local_kinds: &[FastValueKind],
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        let is_tier2 = inliner.is_tier2();
        // OSR only triggers for very hot loops (>5,000 backedges), so always run Cranelift's
        // full Tier-2 `egraph_pass` on `wasm32` even when invoked from a Tier-1 inline provider.
        let _ = is_tier2;
        let wasm_target = &self.tier2_target;
        let mut built = build_fast_ir(
            CompileTarget::Wasm32(wasm_target),
            &self.helper_decls,
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            inliner,
            Some((osr_bci, local_kinds)),
        )?;
        let helper_slots = self.wasm_helper_slot_map(helper_symbols);
        let wasm_bytes = compile_clif_to_wasm(
            &mut built.module_ctx,
            wasm_target,
            &self.helper_decls,
            &helper_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let table_slot = self
            .wasm_host
            .compile_module(&wasm_bytes)
            .map_err(InternalError)?;
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        Ok(FastFunction::new_wasm(
            table_slot,
            wasm_bytes.len(),
            built.arg_kinds,
            built.return_kind,
            built.ic_table,
            Arc::clone(&self.wasm_host),
        ))
    }

    /// Compiles a generic fast-JIT trampoline for any synchronous (or `FastSync`) VM intrinsic.
    ///
    /// Exposes the standard fast-JIT ABI (`(ctx, a0..a_{k-1}) -> i64` for `k <= MAX_REG_ARGS`, or
    /// `(ctx, args_ptr) -> i64` for `k > MAX_REG_ARGS`), packs register arguments onto a stack
    /// slot when `1 <= k <= MAX_REG_ARGS` (or forwards `args_ptr` directly with zero copies for
    /// `k > MAX_REG_ARGS`), and invokes `symbols::CALL_SYNC_INTRINSIC(ctx, desc_ptr, args_ptr)`.
    ///
    /// `owner` is pinned inside the trampoline's [`FastIcTable`] so `desc_ptr` stays valid for as
    /// long as the returned [`FastFunction`] or any inline cache referencing it remains alive.
    ///
    /// # Errors
    /// Returns an error if Cranelift IR verification, compilation, or arena publishing fails.
    #[cfg(not(target_family = "wasm"))]
    pub fn compile_sync_intrinsic_trampoline(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        let arena = self.get_or_init_arena(helper_symbols)?;
        let target_isa = self.target_isa.as_ref();
        let (signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
            CompileTarget::Native(target_isa),
            arena.helper_decls(),
            arg_kinds.len(),
            desc_ptr,
        )?;

        let mut ctrl_plane = codegen::control::ControlPlane::default();
        let (alignment, code_bytes) = {
            let compiled = module_ctx
                .compile(target_isa, &mut ctrl_plane)
                .map_err(|error| {
                    InternalError(format!(
                        "fast JIT sync-intrinsic trampoline compilation failed: {error:?}"
                    ))
                })?;
            (
                u64::from(compiled.buffer.min_alignment),
                compiled.code_buffer().len(),
            )
        };
        let compiled_code = module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError("missing compiled trampoline code buffer".to_owned()))?;
        let code = arena.publish_compiled_function(
            &signature,
            &module_ctx.func,
            alignment,
            compiled_code.code_buffer(),
            compiled_code.buffer.relocs(),
        )?;

        let ic_table = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        ic_table.retain_owner(owner);
        Ok(FastFunction::new(
            code,
            code_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            arena,
        ))
    }

    /// Compiles a generic fast-JIT trampoline for any synchronous (or `FastSync`) VM intrinsic
    /// into a live WebAssembly [`FastFunction`].
    ///
    /// # Errors
    /// Returns an error if IR verification, Wasm lowering, or host module compilation fails.
    #[cfg(target_family = "wasm")]
    pub fn compile_sync_intrinsic_trampoline(
        &self,
        arg_kinds: Vec<FastValueKind>,
        return_kind: FastValueKind,
        desc_ptr: usize,
        owner: Arc<dyn Any + Send + Sync>,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        let (_signature, mut module_ctx) = build_sync_intrinsic_trampoline_ir(
            CompileTarget::Wasm32(&self.tier1_target),
            &self.helper_decls,
            arg_kinds.len(),
            desc_ptr,
        )?;
        let helper_slots = self.wasm_helper_slot_map(helper_symbols);
        let wasm_bytes = compile_clif_to_wasm(
            &mut module_ctx,
            &self.tier1_target,
            &self.helper_decls,
            &helper_slots,
            WasmEmitOptions {
                enable_exc_tag: false,
            },
        )?;
        let table_slot = self
            .wasm_host
            .compile_module(&wasm_bytes)
            .map_err(InternalError)?;
        self.stats
            .compiled_functions
            .fetch_add(1, Ordering::Relaxed);
        let ic_table = Arc::new(FastIcTable::with_extended(
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            Vec::new(),
        ));
        ic_table.retain_owner(owner);
        Ok(FastFunction::new_wasm(
            table_slot,
            wasm_bytes.len(),
            arg_kinds,
            return_kind,
            ic_table,
            Arc::clone(&self.wasm_host),
        ))
    }
}

fn build_helper_slot_map<'a>(
    helper_decls: &HelperDecls,
    entries: impl IntoIterator<Item = (&'a str, u32)>,
) -> AHashMap<&'static str, u32> {
    let mut map: AHashMap<&'static str, u32> = AHashMap::default();
    for (name, slot) in entries {
        for idx in 0..64u32 {
            let Some(canonical) = helper_decls.symbol_name(idx) else {
                break;
            };
            if canonical == name {
                map.insert(canonical, slot);
                break;
            }
        }
    }
    map
}

fn build_sync_intrinsic_trampoline_ir(
    target: CompileTarget<'_>,
    helper_decls: &HelperDecls,
    arity: usize,
    desc_ptr: usize,
) -> Result<(Signature, codegen::Context)> {
    let ptr_type = target.pointer_type();
    let call_conv = target.default_call_conv();

    let mut signature = Signature::new(call_conv);
    signature.params.push(AbiParam::new(ptr_type));
    if arity <= MAX_REG_ARGS {
        for _ in 0..arity {
            signature.params.push(AbiParam::new(types::I64));
        }
    } else {
        signature.params.push(AbiParam::new(ptr_type));
    }
    signature.returns.push(AbiParam::new(types::I64));

    let mut module_ctx = codegen::Context::new();
    module_ctx.func.signature = signature.clone();
    module_ctx.func.name = UserFuncName::default();

    {
        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);
        let call_sync_intrinsic = helper_decls.import_call_sync_intrinsic(builder.func);

        let entry = builder.create_block();
        builder.append_block_params_for_function_params(entry);
        builder.switch_to_block(entry);
        builder.seal_block(entry);

        let params: Vec<Value> = builder.block_params(entry).to_vec();
        let ctx_ptr = params[0];
        let desc_val = builder.ins().iconst(ptr_type, desc_ptr as i64);
        let args_ptr = if arity == 0 {
            builder.ins().iconst(ptr_type, 0)
        } else if arity <= MAX_REG_ARGS {
            let slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (arity * 8) as u32,
                3,
            ));
            for i in 0..arity {
                builder
                    .ins()
                    .stack_store(ptr_type, params[i + 1], slot, (i * 8) as i32);
            }
            builder.ins().stack_addr(ptr_type, slot, 0)
        } else {
            params[1]
        };

        let call = builder
            .ins()
            .call(call_sync_intrinsic, &[ctx_ptr, desc_val, args_ptr]);
        let ret = builder.inst_results(call)[0];
        builder.ins().return_(&[ret]);
        builder.finalize(target.frontend_config());
    }

    if cfg!(debug_assertions)
        && let Err(errors) = codegen::verify_function(&module_ctx.func, target.flags_or_isa())
    {
        return Err(InternalError(format!(
            "fast JIT sync-intrinsic trampoline IR verification failed: {errors}"
        )));
    }
    Ok((signature, module_ctx))
}

pub(super) fn emit_exception_dispatches(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    class_ptr: Value,
    helpers: &FastHelpers,
    shadow: &ShadowState,
    locals: &LocalVariables,
    exception_table: &[ExceptionTableEntry],
    blocks: &AHashMap<usize, Block>,
    pending_dispatches: Vec<PendingExceptionDispatch>,
    mut on_unmatched: impl FnMut(&mut FunctionBuilder<'_>),
) -> Result<()> {
    for disp in pending_dispatches {
        builder.switch_to_block(disp.dispatch_block);
        builder.set_cold_block(disp.dispatch_block);
        // Host errors (`Error::Exit`, runtime shutdown, etc.) and cooperative `wasm32` yields
        // store a small sentinel (`<= COOP_YIELD_SENTINEL`) rather than a Java Throwable pointer
        // and must unwind past all Java handlers, including `finally` (`catch_type == 0`).
        let pending = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            shadow.abi.ctx_pending_exception,
        );
        let is_non_java_sentinel = builder.ins().icmp_imm_u(
            IntCC::UnsignedLessThanOrEqual,
            pending,
            i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
        );
        let host_unwind_block = builder.create_block();
        let java_dispatch_block = builder.create_block();
        builder.set_cold_block(host_unwind_block);
        builder.set_cold_block(java_dispatch_block);
        builder.ins().brif(
            is_non_java_sentinel,
            host_unwind_block,
            &[],
            java_dispatch_block,
            &[],
        );

        builder.switch_to_block(host_unwind_block);
        on_unmatched(builder);

        builder.switch_to_block(java_dispatch_block);
        let pc_u16 = u16::try_from(disp.bci).unwrap_or(u16::MAX);
        // For deduplicated shared dispatch blocks covering multiple throw sites in the same `try`
        // range, compute the union of live reference locals across all matching handlers once.
        let shared_ref_locals: Option<Vec<usize>> = disp.matching_entries.as_ref().map(|indices| {
            let mut union_refs: Vec<usize> = Vec::new();
            for &idx in indices {
                if let Some(e) = exception_table.get(idx)
                    && let Ok(live) = shadow.liveness.at(usize::from(e.handler_pc))
                {
                    for local_idx in live {
                        if !union_refs.contains(&local_idx) {
                            union_refs.push(local_idx);
                        }
                    }
                }
            }
            union_refs
        });
        let mut matched_catch_all = false;
        for entry in exception_table {
            if !entry.range_pc.contains(&pc_u16) {
                continue;
            }
            let handler_pc = usize::from(entry.handler_pc);
            let Some(&handler_block) = blocks.get(&handler_pc) else {
                return Err(InvalidBlockAddress(handler_pc));
            };
            if entry.catch_type == 0 {
                let leaf_prev = if let Some(union_refs) = &shared_ref_locals {
                    shadow.spill_and_link_for_locals(builder, locals, union_refs, disp.bci)?
                } else {
                    shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?
                };
                let call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
                let raw_exc = builder.inst_results(call)[0];
                let exc = i64_to_ptr(builder, shadow.ptr_type, raw_exc);
                shadow.unlink_if_leaf(builder, leaf_prev);
                builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);
                matched_catch_all = true;
                break;
            }
            let leaf_prev = if let Some(union_refs) = &shared_ref_locals {
                shadow.spill_and_link_for_locals(builder, locals, union_refs, disp.bci)?
            } else {
                shadow.spill_and_link(builder, locals, &[], &[], disp.bci)?
            };
            let catch_idx = builder
                .ins()
                .iconst(types::I32, i64::from(entry.catch_type));
            let call = builder
                .ins()
                .call(helpers.exception_matches, &[ctx_ptr, class_ptr, catch_idx]);
            let is_match = builder.inst_results(call)[0];
            shadow.unlink_if_leaf(builder, leaf_prev);
            // A negative return value signals that resolving the catch class threw an error
            // (e.g. `NoClassDefFoundError`, `IllegalAccessError`, `OutOfMemoryError`, or a host
            // error); propagate that error immediately out of this scope without consulting any
            // subsequent handlers (including catch-all `finally` blocks), matching the interpreter.
            let is_err = builder.ins().icmp_imm_s(IntCC::SignedLessThan, is_match, 0);
            let check_match = builder.create_block();
            let take_block = builder.create_block();
            let next_entry = builder.create_block();
            builder.set_cold_block(check_match);
            builder.set_cold_block(take_block);
            builder.set_cold_block(next_entry);
            builder
                .ins()
                .brif(is_err, host_unwind_block, &[], check_match, &[]);

            builder.switch_to_block(check_match);
            builder
                .ins()
                .brif(is_match, take_block, &[], next_entry, &[]);

            builder.switch_to_block(take_block);
            let take_call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
            let raw_exc = builder.inst_results(take_call)[0];
            let exc = i64_to_ptr(builder, shadow.ptr_type, raw_exc);
            builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);

            builder.switch_to_block(next_entry);
        }
        if !matched_catch_all {
            on_unmatched(builder);
        }
    }
    Ok(())
}

pub(crate) fn build_fast_ir(
    target_isa: CompileTarget<'_>,
    helper_decls: &HelperDecls,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    method_ptr: usize,
    heap: FlatHeapAbi,
    inliner: &dyn InlineProvider,
    osr_entry: Option<(usize, &[FastValueKind])>,
) -> Result<BuiltFastIr> {
    if !FastCompiler::can_compile(class_file, method) {
        return Err(UnsupportedMethod(
            "method not eligible for fast JIT".to_owned(),
        ));
    }
    if osr_entry.is_some()
        && method
            .access_flags
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return Err(UnsupportedMethod(
            "OSR not supported on synchronized methods".to_owned(),
        ));
    }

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

    let constant_pool = &class_file.constant_pool;
    let descriptor = constant_pool.try_get_utf8(method.descriptor_index)?;
    let (param_types, ret_type) = FieldType::parse_method_descriptor(descriptor)?;
    let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);
    let is_synchronized = method
        .access_flags
        .contains(MethodAccessFlags::SYNCHRONIZED);

    let mut arg_kinds = Vec::with_capacity(param_types.len() + usize::from(!is_static));
    if !is_static {
        arg_kinds.push(FastValueKind::Object);
    }
    for ft in &param_types {
        arg_kinds.push(field_type_to_value_kind(ft));
    }
    let return_kind = ret_type
        .as_ref()
        .map_or(FastValueKind::Void, field_type_to_value_kind);
    let return_base_type = match ret_type {
        Some(FieldType::Base(bt)) => Some(bt),
        _ => None,
    };

    // Pass 1: recursively plan eligible inline sites and pre-count pinned IC slots + shadow budget.
    let root_has_loop = instructions
        .iter()
        .any(|ins| ins.branch_offsets().any(|off| off <= 0));
    let mut precount = PrecountState::new(
        inliner.is_tier2(),
        inliner.is_mega_specialized(),
        matches!(target_isa, CompileTarget::Wasm32(_)),
        root_has_loop,
    );
    let mut active_methods = AHashMap::default();
    active_methods.insert(method_inline_key(declaring_class_ptr, method), 1);
    let incoming_ref_count = arg_kinds
        .iter()
        .filter(|&&k| k == FastValueKind::Object)
        .count();
    let root_entry_bci = osr_entry.map_or(0, |(bci, _)| bci);
    let root_precomputed_analysis = osr_entry.map(|_| {
        analyze_bytecode_from(
            instructions,
            exception_table,
            declaring_class_ptr,
            inliner,
            false,
            root_entry_bci,
        )
    });
    let raw_shadow_capacity = precount_method(
        &mut precount,
        target_isa,
        inliner,
        &mut active_methods,
        0,
        0,
        0,
        crate::FRAME_ROOT_CAPACITY,
        class_file,
        method,
        declaring_class_ptr,
        osr_entry.is_none(),
        true,
        root_precomputed_analysis,
    )?;

    // Pass 2: intraprocedural escape analysis (Lock Elision + Scalar Replacement) over the planned
    // inline tree (skipped for OSR entries where pre-loop objects already reside on the heap).
    let ea_plan = if osr_entry.is_none() {
        ea::analyze_escape(
            target_isa,
            inliner,
            &precount.inline_plan,
            class_file,
            method,
            declaring_class_ptr,
        )
    } else {
        ea::EaPlan::default()
    };

    let base_shadow = raw_shadow_capacity.saturating_add(ea_plan.extra_shadow_ref_roots);
    let shadow_capacity = if is_synchronized {
        let sync_min = incoming_ref_count.max(2);
        base_shadow.saturating_add(1).max(sync_min)
    } else {
        base_shadow
    };
    if shadow_capacity > crate::FRAME_ROOT_CAPACITY {
        return Err(UnsupportedMethod(
            "fast JIT shadow frame exceeds capacity".to_owned(),
        ));
    }

    let ic_table = Arc::new(FastIcTable::with_extended(
        precount.alloc_count,
        precount.field_count,
        precount.static_count,
        precount.type_check_count,
        precount.aastore_count,
        precount.ldc_count,
        precount.call_count,
        precount.indy_count,
        precount.inline_frames,
    ));
    for owner in precount.retained_owners {
        ic_table.retain_owner(owner);
    }
    for info in ea_plan.scalar_allocs.values() {
        if let Some(o) = &info.owner {
            ic_table.retain_owner(Arc::clone(o));
        }
    }
    let max_call_args = precount.max_call_args;
    let inline_plan = precount.inline_plan;
    let scope_analyses = precount.scope_analyses;

    let ptr_type = target_isa.pointer_type();
    let abi = AbiLayout::for_ptr_type(ptr_type);
    let call_conv = target_isa.default_call_conv();

    // Build function signature:
    // Normal: arity <= 4: (ctx: ptr, a0: i64, ..., a_{k-1}: i64) -> i64
    //         arity >= 5: (ctx: ptr, args_ptr: ptr) -> i64
    // OSR:    (ctx: ptr, locals_ptr: ptr) -> i64
    let make_fast_sig = |arity: usize| -> Signature {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(ptr_type));
        if arity <= MAX_REG_ARGS {
            for _ in 0..arity {
                sig.params.push(AbiParam::new(types::I64));
            }
        } else {
            sig.params.push(AbiParam::new(ptr_type));
        }
        sig.returns.push(AbiParam::new(types::I64));
        sig
    };

    let signature = if osr_entry.is_some() {
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(ptr_type));
        sig.params.push(AbiParam::new(ptr_type));
        sig.returns.push(AbiParam::new(types::I64));
        sig
    } else {
        make_fast_sig(arg_kinds.len())
    };
    let class_name = class_file.class_name()?.to_str_lossy();
    let method_name = constant_pool
        .try_get_utf8(method.name_index)?
        .to_str_lossy();
    let mut module_ctx = codegen::Context::new();
    module_ctx.func.signature = signature.clone();
    module_ctx.func.name = UserFuncName::default();

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut builder = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);

    let helpers = helper_decls.import_into(builder.func);

    // Import direct-call indirect signatures for arities 0..=4 and wide (>=5).
    let direct_sigs = [
        builder.import_signature(make_fast_sig(0)),
        builder.import_signature(make_fast_sig(1)),
        builder.import_signature(make_fast_sig(2)),
        builder.import_signature(make_fast_sig(3)),
        builder.import_signature(make_fast_sig(4)),
        builder.import_signature(make_fast_sig(MAX_REG_ARGS + 1)),
    ];

    let (entry_block, blocks, reference_parameters) = control_flow_graph::get_blocks_for_ptr(
        &mut builder,
        constant_pool,
        instructions,
        exception_table,
        ptr_type,
    )?;
    let ref_param_set: AHashSet<Value> = reference_parameters.iter().copied().collect();
    // Snapshot the exact Java operand-stack parameter signature of every bytecode block
    // BEFORE Cranelift's SSA builder lazily appends local-variable phi parameters via `use_var`.
    let block_stack_params: AHashMap<usize, Vec<(Type, bool)>> = blocks
        .iter()
        .map(|(&pc, &blk)| {
            let params = builder
                .block_params(blk)
                .iter()
                .map(|&v| (builder.func.dfg.value_type(v), ref_param_set.contains(&v)))
                .collect();
            (pc, params)
        })
        .collect();

    builder.switch_to_block(entry_block);
    builder.append_block_params_for_function_params(entry_block);
    let entry_params: Vec<Value> = builder.block_params(entry_block).to_vec();
    let ctx_ptr = *entry_params
        .first()
        .ok_or_else(|| InternalError("missing FastJitContext parameter".to_owned()))?;

    // Declare and initialize Java local variables from incoming fast ABI parameters (or OSR locals).
    let has_tail_self_call = osr_entry.is_none()
        && !precount.tail_self_call_bcis.is_empty()
        && precount.call_count == precount.tail_self_call_bcis.len()
        && precount.indy_count == 0;
    let written_locals = written_local_slots(instructions);
    let mut locals = LocalVariables::new_for_ptr(ptr_type);
    let mut raw_entry_args = Vec::new();
    let mut typed_entry_args = Vec::new();
    let mut param_slots: Vec<(usize, StackType)> = Vec::new();
    if let Some((osr_bci, osr_local_kinds)) = osr_entry {
        if !blocks.contains_key(&osr_bci)
            || !block_stack_params.get(&osr_bci).is_some_and(Vec::is_empty)
        {
            return Err(UnsupportedMethod(
                "OSR entry target must be an empty-stack block header".to_owned(),
            ));
        }
        let locals_ptr = *entry_params
            .get(1)
            .ok_or_else(|| InternalError("missing OSR locals_ptr parameter".to_owned()))?;
        for (slot_idx, &kind) in osr_local_kinds.iter().enumerate() {
            let stack_ty = match kind {
                FastValueKind::Void => continue,
                FastValueKind::Int => StackType::Primitive(types::I32),
                FastValueKind::Long => StackType::Primitive(types::I64),
                FastValueKind::Float => StackType::Primitive(types::F32),
                FastValueKind::Double => StackType::Primitive(types::F64),
                FastValueKind::Object => StackType::Reference,
            };
            let raw_u64 = builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                locals_ptr,
                (slot_idx * 8) as i32,
            );
            let typed = decode_raw_to_stack_type(&mut builder, ptr_type, stack_ty, raw_u64);
            if written_locals.contains(&slot_idx) {
                let var = locals.declare(&mut builder, slot_idx, stack_ty);
                builder.def_var(var, typed);
            } else {
                locals.declare_immutable(slot_idx, stack_ty, typed);
            }
            param_slots.push((slot_idx, stack_ty));
        }
    } else {
        let mut local_idx = 0usize;
        let param_stack_types: Vec<StackType> = std::iter::once(StackType::Reference)
            .take(usize::from(!is_static))
            .chain(param_types.iter().map(field_type_to_stack_type))
            .collect();
        raw_entry_args.reserve(param_stack_types.len());
        typed_entry_args.reserve(param_stack_types.len());
        param_slots.reserve(param_stack_types.len());
        for (arg_i, &kind) in param_stack_types.iter().enumerate() {
            let raw_u64 = if arg_kinds.len() <= MAX_REG_ARGS {
                *entry_params
                    .get(arg_i + 1)
                    .ok_or_else(|| InternalError("missing register argument".to_owned()))?
            } else {
                let args_ptr = *entry_params
                    .get(1)
                    .ok_or_else(|| InternalError("missing args_ptr".to_owned()))?;
                builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    args_ptr,
                    (arg_i * 8) as i32,
                )
            };
            raw_entry_args.push(raw_u64);
            let typed = decode_raw_to_stack_type(&mut builder, ptr_type, kind, raw_u64);
            typed_entry_args.push(typed);
            if !has_tail_self_call && !written_locals.contains(&local_idx) {
                locals.declare_immutable(local_idx, kind, typed);
            } else {
                let var = locals.declare(&mut builder, local_idx, kind);
                builder.def_var(var, typed);
            }
            param_slots.push((local_idx, kind));
            local_idx += if kind.is_category_two() { 2 } else { 1 };
        }
    }
    for ins in instructions {
        if let Some((index, ft)) = ins.local_type()? {
            locals.ensure_declared(&mut builder, index, field_type_to_stack_type(&ft));
        }
    }

    // Declare zero-initialized Cranelift SSA variables for all Escape-Analysis scalar-replaced
    // objects so every field variable is defined across the entire CFG and every reference field
    // is tracked in `ShadowState::virtual_ref_vars` for GC safepoints.
    let mut virtual_objs: AHashMap<ea::AllocKey, VirtualObject> = AHashMap::default();
    let mut virtual_ref_vars: Vec<Variable> = Vec::new();
    for (&alloc_key, info) in &ea_plan.scalar_allocs {
        let mut fields = AHashMap::default();
        for f in &info.fields {
            let (ty, zero) = match f.kind {
                FastFieldKind::Boolean
                | FastFieldKind::Byte
                | FastFieldKind::Char
                | FastFieldKind::Short
                | FastFieldKind::Int => (types::I32, builder.ins().iconst(types::I32, 0)),
                FastFieldKind::Long => (types::I64, builder.ins().iconst(types::I64, 0)),
                FastFieldKind::Reference => (ptr_type, builder.ins().iconst(ptr_type, 0)),
                FastFieldKind::Float => (types::F32, builder.ins().f32const(0.0)),
                FastFieldKind::Double => (types::F64, builder.ins().f64const(0.0)),
            };
            let var = builder.declare_var(ty);
            builder.def_var(var, zero);
            if f.kind == FastFieldKind::Reference {
                virtual_ref_vars.push(var);
            }
            fields.insert(f.byte_offset, (var, f.kind));
        }
        virtual_objs.insert(alloc_key, VirtualObject { fields });
    }

    let depth_cost = frame_depth_cost(shadow_capacity, max_call_args);
    let has_calls = precount.call_count > 0 || precount.indy_count > 0;
    let is_leaf_frame = osr_entry.is_none()
        && depth_cost <= 2
        && shadow_capacity <= 96
        && !is_synchronized
        && !precount.has_loops
        && !precount.has_hot_allocs
        && !precount.has_monitors
        && (precount.hot_call_count == 0
            || (precount.hot_call_count <= 2 && !precount.has_entry_call))
        && precount.indy_count == 0
        && precount.hot_ldc_count == 0
        && precount.hot_type_check_count == 0
        && precount.hot_aastore_count == 0
        && !precount.has_hot_unfolded_ic_slow
        && class_name != "jdk/internal/vm/vector/VectorSupport";

    // Compute backward reference liveness and allocate ShadowFrame on native stack.
    // Leaf frames skip prologue shadow-frame allocation/linking completely on the hot path and
    // lazily materialize/link a minimal `FastShadowFrame` only inside cold throw / catch / SATB paths.
    let ref_local_indices = locals.reference_indices();
    let liveness = ReferenceLiveness::new(instructions, exception_table, ref_local_indices)?;
    let class_ptr = builder.ins().iconst(ptr_type, declaring_class_ptr as i64);
    let method_ptr_val = builder.ins().iconst(ptr_type, method_ptr as i64);
    let ic_table_ptr = builder
        .ins()
        .iconst(ptr_type, Arc::as_ptr(&ic_table) as usize as i64);
    let (frame_slot, roots_slot, leaf_meta) = if is_leaf_frame {
        (
            Rc::new(Cell::new(None)),
            Rc::new(Cell::new(None)),
            Some(LeafShadowMeta {
                ctx_ptr,
                class_ptr,
                method_ptr: method_ptr_val,
                ic_table_ptr,
            }),
        )
    } else {
        let sf = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            abi.sf_size,
            3,
        ));
        let rs = (shadow_capacity > 0).then(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (shadow_capacity * 8) as u32,
                3,
            ))
        });
        (Rc::new(Cell::new(Some(sf))), Rc::new(Cell::new(rs)), None)
    };
    let pinned_roots: Vec<Value> = if !is_leaf_frame && osr_entry.is_none() && !has_tail_self_call {
        let mut pinned = Vec::new();
        for (&(slot_idx, kind), &typed_val) in param_slots.iter().zip(typed_entry_args.iter()) {
            if kind == StackType::Reference
                && !written_locals.contains(&slot_idx)
                && pinned.len() < shadow_capacity
                && !pinned.contains(&typed_val)
            {
                pinned.push(typed_val);
            }
        }
        pinned
    } else {
        Vec::new()
    };
    let mut shadow = ShadowState {
        ptr_type,
        abi,
        liveness,
        frame_slot,
        roots_slot,
        capacity: shadow_capacity,
        pinned_roots,
        inherited_roots: Vec::new(),
        virtual_ref_vars,
        inline_frame_id: 0,
        leaf_meta,
    };

    let call_args_slot = (max_call_args > 0).then(|| {
        builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (max_call_args * 8) as u32,
            3,
        ))
    });

    // Load immutable GC context fields conditionally: load the `readonly` safepoint flag pointer
    // only when the method (or an inlined callee) contains a backward branch, and load GC barrier
    // context fields only when hot-path reference stores exist (cold-path stores load lazily).
    let safepoint_flag_ptr = (precount.has_loops && !abi.is_wasm32).then(|| {
        builder.ins().load(
            ptr_type,
            MemFlagsData::trusted().with_readonly(true),
            ctx_ptr,
            abi.ctx_safepoint_flag,
        )
    });
    let wasm_coop_chunk = (precount.has_loops && abi.is_wasm32).then(|| {
        let chunk_var = builder.declare_var(types::I32);
        let init_var = builder.declare_var(types::I32);
        let b = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_coop_budget,
        );
        let cap = builder.ins().iconst(types::I32, 1024);
        let chunk = builder.ins().umin(b, cap);
        builder.def_var(chunk_var, chunk);
        builder.def_var(init_var, chunk);
        (chunk_var, init_var)
    });
    if cfg!(target_family = "wasm")
        && abi.is_wasm32
        && !inliner.is_tier2()
        && (precount.call_count > 0 || precount.indy_count > 0)
    {
        // Lightweight Tier-1 invocation counter on single-threaded `wasm32`: promotes only truly
        // hot functions (>= `T1_PROMOTE_THRESHOLD`) to Tier-2 and forces an immediate safepoint
        // poll on the triggering call (zero overhead in Tier-2/T3/T4).
        let inv_ptr = builder
            .ins()
            .iconst(ptr_type, ic_table.t1_invocations_ptr() as usize as i64);
        let inv = builder
            .ins()
            .load(types::I32, MemFlagsData::trusted(), inv_ptr, 0);
        let next_inv = builder.ins().iadd_imm_s(inv, 1);
        builder
            .ins()
            .store(MemFlagsData::trusted(), next_inv, inv_ptr, 0);
        let promote_threshold = if precount.has_loops {
            FastIcTable::T1_PROMOTE_LOOP_THRESHOLD
        } else if instructions.len() > 80 {
            FastIcTable::T1_PROMOTE_LARGE_THRESHOLD
        } else {
            FastIcTable::T1_PROMOTE_THRESHOLD
        };
        let reached =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, next_inv, i64::from(promote_threshold));
        let t1_mark = builder.create_block();
        let t1_cont = builder.create_block();
        builder.set_cold_block(t1_mark);
        builder.ins().brif(reached, t1_mark, &[], t1_cont, &[]);
        builder.seal_block(t1_mark);
        builder.switch_to_block(t1_mark);
        let ready_ptr = builder
            .ins()
            .iconst(ptr_type, ic_table.t1_promote_ready_ptr() as usize as i64);
        let one = builder.ins().iconst(types::I32, 1);
        builder
            .ins()
            .store(MemFlagsData::trusted(), one, ready_ptr, 0);
        let zero = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .store(MemFlagsData::trusted(), zero, ctx_ptr, abi.ctx_coop_budget);
        builder.ins().jump(t1_cont, &[]);
        builder.seal_block(t1_cont);
        builder.switch_to_block(t1_cont);
    }
    let (satb_active_ptr, card_table_bias, arena_base, arena_len) = if precount.has_hot_ref_stores {
        let ro = MemFlagsData::trusted().with_readonly(true);
        let satb = Some(
            builder
                .ins()
                .load(ptr_type, ro, ctx_ptr, abi.ctx_satb_active),
        );
        if heap.inline_cards_offset != 0 {
            // Pure slab target uses inline per-block card marking (zero global card-table bias loads).
            (satb, None, None, None)
        } else {
            (
                satb,
                Some(
                    builder
                        .ins()
                        .load(ptr_type, ro, ctx_ptr, abi.ctx_card_table_bias),
                ),
                Some(
                    builder
                        .ins()
                        .load(ptr_type, ro, ctx_ptr, abi.ctx_arena_base),
                ),
                Some(builder.ins().load(ptr_type, ro, ctx_ptr, abi.ctx_arena_len)),
            )
        }
    } else {
        (None, None, None, None)
    };

    // Shared epilogue block: releases `ACC_SYNCHRONIZED` monitor (if any), pops ShadowFrame,
    // decrements call_depth, and returns u64. Leaf frames return directly with zero overhead.
    let epilogue_block = builder.create_block();
    builder.append_block_param(epilogue_block, types::I64);
    let epilogue_no_unlock = if is_synchronized {
        let blk = builder.create_block();
        builder.append_block_param(blk, types::I64);
        blk
    } else {
        epilogue_block
    };

    let prev_shadow = if is_leaf_frame {
        None
    } else {
        // Call depth guard (prevents native stack overflow on unbounded Java recursion).
        let max_allowed_depth = MAX_FAST_CALL_DEPTH.saturating_sub(depth_cost);
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_call_depth,
        );
        let overflowed = builder.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThan,
            depth,
            i64::from(max_allowed_depth),
        );
        let overflow_block = builder.create_block();
        let prologue_ok = builder.create_block();
        builder.set_cold_block(overflow_block);
        builder
            .ins()
            .brif(overflowed, overflow_block, &[], prologue_ok, &[]);
        builder.seal_block(overflow_block);
        builder.seal_block(prologue_ok);

        builder.switch_to_block(overflow_block);
        let bci_zero = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .call(helpers.throw_stack_overflow, &[ctx_ptr, bci_zero]);
        let ret_zero = builder.ins().iconst(types::I64, 0);
        builder.ins().return_(&[ret_zero]);

        builder.switch_to_block(prologue_ok);
        let depth_inc = builder.ins().iadd_imm_s(depth, i64::from(depth_cost));
        builder.ins().store(
            MemFlagsData::trusted(),
            depth_inc,
            ctx_ptr,
            abi.ctx_call_depth,
        );

        // Link ShadowFrame onto thread's chain (always linked for exact call-frame metadata).
        let sf = shadow.ensure_frame_slot(&mut builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_shadow_frame_top,
        );
        let init_cnt = builder
            .ins()
            .iconst(ptr_type, shadow.pinned_roots.len() as i64);
        let zero_meta = builder.ins().iconst(types::I64, 0);
        let slots_addr = if let Some(rs) = shadow.ensure_roots_slot(&mut builder) {
            for (idx, &val) in shadow.pinned_roots.iter().enumerate() {
                let wide = ptr_to_i64(&mut builder, ptr_type, val);
                builder
                    .ins()
                    .stack_store(ptr_type, wide, rs, (idx * 8) as i32);
            }
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder.ins().stack_store(ptr_type, prev, sf, abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, init_cnt, sf, abi.sf_count);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, abi.sf_slots);
        builder
            .ins()
            .stack_store(ptr_type, class_ptr, sf, abi.sf_class_ptr);
        builder
            .ins()
            .stack_store(ptr_type, method_ptr_val, sf, abi.sf_method_ptr);
        builder
            .ins()
            .stack_store(ptr_type, ic_table_ptr, sf, abi.sf_ic_table_ptr);
        // Zero both `current_bci` and `inline_frame_id` in a single 64-bit store.
        builder
            .ins()
            .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            ctx_ptr,
            abi.ctx_shadow_frame_top,
        );
        Some(prev)
    };

    let Some(&block_zero) = blocks.get(&0) else {
        return Err(InvalidBlockAddress(0));
    };
    // Only eliminate tail self-recursion when the method contains no other observable calls;
    // otherwise a callee (such as `StackWalker`, `Thread.getStackTrace`, or an exception
    // constructor) could observe the missing recursive stack frames.
    let tail_call = has_tail_self_call.then(|| {
        let depth_var = builder.declare_var(types::I32);
        let zero_d = builder.ins().iconst(types::I32, 0);
        builder.def_var(depth_var, zero_d);
        TailCallTarget {
            loop_block: block_zero,
            param_slots: param_slots.clone(),
            depth_var,
            tail_bcis: precount.tail_self_call_bcis,
        }
    });
    let entry_jump_target = if let Some((osr_bci, _)) = osr_entry {
        let Some(&osr_block) = blocks.get(&osr_bci) else {
            return Err(InvalidBlockAddress(osr_bci));
        };
        osr_block
    } else {
        block_zero
    };
    let mut deopt_sites: Vec<DeoptSite> = Vec::new();
    let mut deopt_vals_slot: Option<StackSlot> = None;
    let sync_monitor_obj = if is_synchronized {
        let emit_sync_prologue_pending_check =
            |b: &mut FunctionBuilder<'_>,
             deopt_sites: &mut Vec<DeoptSite>,
             deopt_vals_slot: &mut Option<StackSlot>,
             ok_target: Block| {
                let pending = b.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    ctx_ptr,
                    abi.ctx_pending_exception,
                );
                let zero_ret = b.ins().iconst(types::I64, 0);
                if !abi.is_wasm32 {
                    b.ins().brif(
                        pending,
                        epilogue_no_unlock,
                        &[BlockArg::Value(zero_ret)],
                        ok_target,
                        &[],
                    );
                    return;
                }
                let exc_blk = b.create_block();
                let coop_blk = b.create_block();
                b.set_cold_block(exc_blk);
                b.set_cold_block(coop_blk);
                b.ins().brif(pending, exc_blk, &[], ok_target, &[]);
                b.seal_block(exc_blk);
                b.switch_to_block(exc_blk);
                let is_coop = b.ins().icmp_imm_u(
                    IntCC::Equal,
                    pending,
                    i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
                );
                b.ins().brif(
                    is_coop,
                    coop_blk,
                    &[],
                    epilogue_no_unlock,
                    &[BlockArg::Value(zero_ret)],
                );
                b.seal_block(coop_blk);
                b.switch_to_block(coop_blk);
                let mut local_descs = Vec::with_capacity(param_slots.len());
                let mut flat_vals = Vec::with_capacity(param_slots.len());
                for (&(slot, _), (&raw_arg, &kind)) in param_slots
                    .iter()
                    .zip(raw_entry_args.iter().zip(&arg_kinds))
                {
                    local_descs.push((slot as u16, kind));
                    flat_vals.push(raw_arg);
                }
                let site_id = deopt_sites.len() as i64;
                deopt_sites.push(DeoptSite {
                    frames: vec![crate::fast::abi::DeoptFrameDesc {
                        class_ptr: declaring_class_ptr,
                        method_ptr,
                        bci: 0,
                        locals: local_descs.into_boxed_slice(),
                        stack: Box::new([]),
                        has_return_type: ret_type.is_some(),
                    }]
                    .into_boxed_slice(),
                    reason: crate::fast::abi::DeoptReason::CoopYield,
                });
                let vals_ptr = if flat_vals.is_empty() {
                    b.ins().iconst(ptr_type, 0)
                } else {
                    let need_bytes = (flat_vals.len() * 8) as u32;
                    let slot = if let Some(existing) = *deopt_vals_slot {
                        let data = &mut b.func.sized_stack_slots[existing];
                        if data.size < need_bytes {
                            data.size = need_bytes;
                        }
                        existing
                    } else {
                        let fresh = b.create_sized_stack_slot(StackSlotData::new(
                            StackSlotKind::ExplicitSlot,
                            need_bytes,
                            3,
                        ));
                        *deopt_vals_slot = Some(fresh);
                        fresh
                    };
                    for (i, &val) in flat_vals.iter().enumerate() {
                        b.ins().stack_store(ptr_type, val, slot, (i * 8) as i32);
                    }
                    b.ins().stack_addr(ptr_type, slot, 0)
                };
                let site_v = b.ins().iconst(types::I32, site_id);
                let nvals_v = b.ins().iconst(types::I32, flat_vals.len() as i64);
                let call = b.ins().call(
                    helpers.deopt_trap,
                    &[ctx_ptr, site_v, ic_table_ptr, vals_ptr, nvals_v],
                );
                let ret = b.inst_results(call)[0];
                b.ins().jump(epilogue_no_unlock, &[BlockArg::Value(ret)]);
            };
        let spill_entry_refs = |b: &mut FunctionBuilder<'_>| -> Result<()> {
            if let Some(rs) = shadow.ensure_roots_slot(b) {
                let mut ref_idx = 0usize;
                for (&raw_arg, &kind) in raw_entry_args.iter().zip(&arg_kinds) {
                    if kind == FastValueKind::Object && ref_idx < shadow.capacity {
                        b.ins()
                            .stack_store(ptr_type, raw_arg, rs, (ref_idx * 8) as i32);
                        ref_idx += 1;
                    }
                }
                let cnt = b.ins().iconst(ptr_type, ref_idx as i64);
                let sf = shadow.ensure_frame_slot(b);
                b.ins().stack_store(ptr_type, cnt, sf, abi.sf_count);
            }
            Ok(())
        };
        let monitor_obj = if is_static {
            spill_entry_refs(&mut builder)?;
            let call = builder
                .ins()
                .call(helpers.monitorenter_static, &[ctx_ptr, class_ptr]);
            let raw_m_obj = builder.inst_results(call)[0];
            let m_obj = i64_to_ptr(&mut builder, ptr_type, raw_m_obj);
            emit_sync_prologue_pending_check(
                &mut builder,
                &mut deopt_sites,
                &mut deopt_vals_slot,
                block_zero,
            );
            m_obj
        } else {
            let this_obj = *typed_entry_args
                .first()
                .ok_or_else(|| InternalError("missing synchronized receiver".to_owned()))?;
            emit_inline_thin_monitorenter(
                &mut builder,
                ctx_ptr,
                heap,
                this_obj,
                0,
                helpers.monitorenter,
                spill_entry_refs,
                |b, done| {
                    emit_sync_prologue_pending_check(
                        b,
                        &mut deopt_sites,
                        &mut deopt_vals_slot,
                        done,
                    );
                },
            )?;
            builder.ins().jump(block_zero, &[]);
            this_obj
        };
        // Keep the locked monitor object rooted across every GC safepoint/call in the method
        // even if bytecode overwrites local 0 (`this`).
        shadow.inherited_roots.push(monitor_obj);
        Some(monitor_obj)
    } else {
        let emitted_simd_preamble = osr_entry.is_none()
            && class_name == "jdk/internal/vm/vector/VectorSupport"
            && crate::fast::simd::supports_simd_128(target_isa)
            && crate::fast::simd::emit_vector_support_preamble(
                &mut builder,
                target_isa,
                &heap,
                ctx_ptr,
                method_name.as_ref(),
                descriptor.to_str_lossy().as_ref(),
                &raw_entry_args,
                block_zero,
                epilogue_block,
            );
        if !emitted_simd_preamble {
            builder.ins().jump(entry_jump_target, &[]);
        }
        None
    };
    if !has_tail_self_call
        && osr_entry.is_none()
        && !has_branch_to_zero(instructions, exception_table)
    {
        builder.seal_block(block_zero);
    }
    let entry_block_switched = osr_entry.is_none();
    if entry_block_switched {
        builder.switch_to_block(block_zero);
    }

    let mut stack = OperandStack::with_capacity_and_ptr(max_stack, ptr_type);
    stack.mark_references(reference_parameters);

    let mut pending_dispatches: Vec<PendingExceptionDispatch> = Vec::new();
    let mut cursors = IcCursors::default();
    let mut call_site_locations: Vec<(usize, usize, u32)> = Vec::with_capacity(precount.call_count);

    let method_kind_flags: i32 = match method_name.as_ref() {
        "<init>" => 1 << 30,
        "<clinit>" => 1 << 29,
        _ => 0,
    };
    let emit_final_freeze =
        method_name.as_ref() == "<init>" && class_has_final_instance_fields(class_file);
    let mut initial_elision = super::BarrierElisionState::default();
    // Every non-static JVM method is guaranteed to have a non-null receiver (`this`) at entry.
    if !is_static && let Some(&this_val) = typed_entry_args.first() {
        initial_elision.record_non_null(this_val);
    }
    // Primitive `byte[]` and `boolean[]` parameters are final array types: record exact `type_id`
    // so `bastore` skips its runtime `boolean[]`-masking check.
    let param_arg_offset = usize::from(!is_static);
    for (idx, ft) in param_types.iter().enumerate() {
        if let Some(&arg_val) = typed_entry_args.get(idx + param_arg_offset) {
            match ft {
                FieldType::Array(inner) if matches!(**inner, FieldType::Base(BaseType::Byte)) => {
                    initial_elision.record_type_id(arg_val, heap.type_id_byte_array);
                }
                FieldType::Array(inner)
                    if matches!(**inner, FieldType::Base(BaseType::Boolean)) =>
                {
                    initial_elision.record_type_id(arg_val, heap.type_id_boolean_array);
                }
                _ => {}
            }
        }
    }
    {
        let mut emit = EmitCtx {
            isa: target_isa,
            ptr_type,
            abi,
            heap,
            constant_pool,
            exception_table,
            helpers: &helpers,
            shadow: &shadow,
            ctx_ptr,
            class_ptr,
            method_ptr: method_ptr_val,
            declaring_class_ptr,
            declaring_method_ptr: method_ptr,
            ic_table_ptr,
            safepoint_flag_ptr,
            wasm_coop_chunk,
            satb_active_ptr,
            card_table_bias,
            arena_base,
            arena_len,
            has_calls,
            has_monitors: precount.has_monitors,
            sync_monitor_obj: if is_static { None } else { sync_monitor_obj },
            max_locals: usize::from(max_locals),
            param_slots,
            deopt_local_types: AHashMap::default(),
            tail_call,
            block_terminated_override: false,
            rce_elided_bcis: AHashSet::default(),
            epilogue_block,
            epilogue_no_unlock_block: epilogue_no_unlock,
            return_block: epilogue_block,
            return_emitted: false,
            call_args_slot,
            deopt_vals_slot: &mut deopt_vals_slot,
            direct_sigs,
            pending_dispatches: &mut pending_dispatches,
            shared_dispatch_blocks: AHashMap::default(),
            direct_npe_handlers: AHashMap::default(),
            direct_aioobe_handlers: AHashMap::default(),
            outer_direct_npe: None,
            outer_direct_aioobe: None,
            throw_policy: ThrowPolicy::Local { fallback: None },
            ic_table: &ic_table,
            method_kind_flags,
            emit_final_freeze,
            return_base_type,
            has_return_type: ret_type.is_some(),
            coop_yield_block: None,
            scope_id: 0,
            entry_bci: root_entry_bci,
            entry_block_switched,
            cursors: &mut cursors,
            call_site_locations: &mut call_site_locations,
            deopt_sites: &mut deopt_sites,
            deopt_chain: &[],
            inliner,
            inline_plan: &inline_plan,
            scope_analyses: &scope_analyses,
            ea_plan: &ea_plan,
            virtual_objs: &virtual_objs,
            barrier_elision: initial_elision,
            in_cold_bytecode: false,
            in_throw_only_bytecode: false,
        };
        emit_bytecode_loop(
            &mut emit,
            &mut builder,
            &blocks,
            &block_stack_params,
            &locals,
            &mut stack,
            instructions,
        )?;
    }
    ic_table.set_call_site_locations(call_site_locations);
    if !deopt_sites.is_empty() {
        ic_table.set_deopt_sites(deopt_sites);
    }

    // Emit all exception dispatch blocks for covered throwing instructions.
    emit_exception_dispatches(
        &mut builder,
        ctx_ptr,
        class_ptr,
        &helpers,
        &shadow,
        &locals,
        exception_table,
        &blocks,
        pending_dispatches,
        |b| {
            let zero = b.ins().iconst(types::I64, 0);
            b.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);
        },
    )?;

    // Emit shared epilogue block.
    builder.switch_to_block(epilogue_block);
    let ret_val = builder.block_params(epilogue_block)[0];
    if let Some(monitor_obj) = sync_monitor_obj {
        let spill_exit_roots = |b: &mut FunctionBuilder<'_>| -> Result<()> {
            let sf = shadow.ensure_frame_slot(b);
            // Root both the locked monitor object and any returned reference while releasing the
            // monitor (in case an unbalanced unlock triggers `IllegalMonitorStateException`).
            if let Some(rs) = shadow.ensure_roots_slot(b) {
                let monitor_obj64 = ptr_to_i64(b, ptr_type, monitor_obj);
                b.ins().stack_store(ptr_type, monitor_obj64, rs, 0);
                let root_cnt = if return_kind == FastValueKind::Object {
                    b.ins().stack_store(ptr_type, ret_val, rs, 8);
                    2i64
                } else {
                    1i64
                };
                let cnt = b.ins().iconst(ptr_type, root_cnt);
                b.ins().stack_store(ptr_type, cnt, sf, abi.sf_count);
            }
            let zero_meta = b.ins().iconst(types::I64, 0);
            b.ins()
                .stack_store(ptr_type, zero_meta, sf, abi.sf_current_bci);
            Ok(())
        };
        if is_static {
            spill_exit_roots(&mut builder)?;
            let zero_u32 = builder.ins().iconst(types::I32, 0);
            let monitor_obj64 = ptr_to_i64(&mut builder, ptr_type, monitor_obj);
            builder
                .ins()
                .call(helpers.monitorexit, &[ctx_ptr, zero_u32, monitor_obj64]);
        } else {
            emit_inline_thin_monitorexit(
                &mut builder,
                ctx_ptr,
                heap,
                monitor_obj,
                0,
                helpers.monitorexit,
                spill_exit_roots,
                |b, done| {
                    b.ins().jump(done, &[]);
                },
            )?;
        }
        builder
            .ins()
            .jump(epilogue_no_unlock, &[BlockArg::Value(ret_val)]);

        builder.switch_to_block(epilogue_no_unlock);
    }
    let final_ret = builder.block_params(epilogue_no_unlock)[0];
    if let Some((chunk_var, init_var)) = wasm_coop_chunk {
        let taken = builder.use_var(init_var);
        let cur = builder.use_var(chunk_var);
        let used = builder.ins().isub(taken, cur);
        let global_b = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_coop_budget,
        );
        let rem = builder.ins().isub(global_b, used);
        let zero = builder.ins().iconst(types::I32, 0);
        let clamped = builder.ins().smax(rem, zero);
        builder.ins().store(
            MemFlagsData::trusted(),
            clamped,
            ctx_ptr,
            abi.ctx_coop_budget,
        );
    }
    if let Some(prev) = prev_shadow {
        builder.ins().store(
            MemFlagsData::trusted(),
            prev,
            ctx_ptr,
            abi.ctx_shadow_frame_top,
        );
        let cur_depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_call_depth,
        );
        let dec_depth = builder.ins().iadd_imm_s(cur_depth, -i64::from(depth_cost));
        builder.ins().store(
            MemFlagsData::trusted(),
            dec_depth,
            ctx_ptr,
            abi.ctx_call_depth,
        );
    }
    builder.ins().return_(&[final_ret]);

    builder.seal_all_blocks();
    builder.finalize(target_isa.frontend_config());

    if cfg!(debug_assertions)
        && let Err(errors) = codegen::verify_function(&module_ctx.func, target_isa.flags_or_isa())
    {
        return Err(InternalError(format!(
            "fast JIT IR verification failed for {method_name}{descriptor}: {errors}"
        )));
    }

    Ok(BuiltFastIr {
        signature,
        module_ctx,
        arg_kinds,
        return_kind,
        ic_table,
    })
}

#[cfg(not(target_family = "wasm"))]
fn compile_to_ir_and_code(
    target_isa: &dyn TargetIsa,
    helper_decls: &HelperDecls,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    method_ptr: usize,
    heap: FlatHeapAbi,
    inliner: &dyn InlineProvider,
    osr_entry: Option<(usize, &[FastValueKind])>,
) -> Result<CompiledFastIr> {
    let mut built = build_fast_ir(
        CompileTarget::Native(target_isa),
        helper_decls,
        class_file,
        method,
        declaring_class_ptr,
        method_ptr,
        heap,
        inliner,
        osr_entry,
    )?;

    let mut ctrl_plane = codegen::control::ControlPlane::default();
    let (alignment, code_bytes) = {
        let compiled = built
            .module_ctx
            .compile(target_isa, &mut ctrl_plane)
            .map_err(|error| InternalError(format!("fast JIT compilation failed: {error:?}")))?;
        (
            u64::from(compiled.buffer.min_alignment),
            compiled.code_buffer().len(),
        )
    };

    Ok(CompiledFastIr {
        signature: built.signature,
        module_ctx: built.module_ctx,
        alignment,
        code_bytes,
        arg_kinds: built.arg_kinds,
        return_kind: built.return_kind,
        ic_table: built.ic_table,
    })
}

#[cfg(all(test, not(target_family = "wasm")))]
mod windows_abi_tests {
    use super::*;
    use cranelift::codegen::RelocTarget;
    use cranelift::codegen::binemit::Reloc;
    use cranelift::codegen::ir::{ExternalName, LibCall};
    use cranelift::codegen::isa::CallConv;
    use cranelift::codegen::settings::ProbestackStrategy;
    use ristretto_classfile::attributes::{ExceptionTableEntry, MaxLocals, MaxStack};
    use ristretto_classfile::{ClassAccessFlags, ConstantPool};

    const TEST_HEAP: FlatHeapAbi = FlatHeapAbi {
        header_size: 16,
        mark_word_offset: 0,
        type_id_offset: 8,
        aux_offset: 12,
        block_mask: 0x7FFF,
        obj_start_bitmap_offset: 0,
        inline_cards_offset: 0,
        max_immix_object_size: 8192,
        card_shift: 9,
        card_dirty: 1,
        arena_always_contiguous: false,
        type_id_boolean_array: 1,
        type_id_byte_array: 2,
        type_id_char_array: 3,
        type_id_short_array: 4,
        type_id_int_array: 5,
        type_id_long_array: 6,
        type_id_float_array: 7,
        type_id_double_array: 8,
    };

    fn windows_target_isa(triple: &str) -> Result<isa::OwnedTargetIsa> {
        let is_x86_64 = triple.starts_with("x86_64");
        let isa_builder = isa::lookup_by_name(triple)
            .map_err(|e| InternalError(format!("target {triple} unavailable: {e}")))?;
        let flags = build_isa_flags(is_x86_64)?;
        Ok(isa_builder.finish(flags)?)
    }

    fn verify_windows_target_compilation(triple: &str, expect_pic: bool) -> Result<()> {
        let isa = windows_target_isa(triple)?;
        assert_eq!(isa.default_call_conv(), CallConv::WindowsFastcall);
        assert!(isa.flags().enable_probestack());
        assert_eq!(
            isa.flags().probestack_strategy(),
            ProbestackStrategy::Inline
        );
        assert!(!isa.flags().use_colocated_libcalls());
        assert_eq!(isa.flags().is_pic(), expect_pic);

        let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

        // 1. Wide-arity (6 args) method calling `invokestatic` (9-arg `jit_fast_invoke_slow`) and
        //    `putfield` (8-arg `jit_fast_putfield_slow`) to exercise stack-passed arguments under
        //    both Win64 (>4 args) and WinARM64 (>8 args) `WindowsFastcall`.
        {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class("WinAbiWide")?;
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8("wideAndCalls")?;
            let desc_idx = pool.add_utf8("(Ljava/lang/Object;IIIII)I")?;
            let field_ref = pool.add_field_ref(this_class, "f", "I")?;
            let method_ref = pool.add_method_ref(this_class, "callee", "(IIIII)I")?;
            let instructions = vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Putfield(field_ref),
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::Iload_3,
                Instruction::Iload(4),
                Instruction::Iload(5),
                Instruction::Invokestatic(method_ref),
                Instruction::Ireturn,
            ];
            let max_stack = instructions.max_stack(&pool)?;
            let mut method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![],
            };
            let max_locals = instructions.max_locals(&pool, &method)?;
            method.attributes.push(Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals,
                code: instructions,
                exception_table: vec![],
                attributes: vec![],
            });
            let cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            };
            let compiled = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert_compiled_windows_relocs(triple, &compiled)?;
        }

        // 2. Floating-point `frem`/`drem` helper calls (XMM / V-register ABI) + large 16 KiB
        //    shadow root buffer triggering inline stack probing (must NOT emit `__chkstk` libcall).
        {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class("WinAbiProbeAndFp")?;
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8("fpAndProbe")?;
            let desc_idx = pool.add_utf8("(FFDD)D")?;
            let instructions = vec![
                Instruction::Fload_0,
                Instruction::Fload_1,
                Instruction::Frem,
                Instruction::F2d,
                Instruction::Dload_2,
                Instruction::Dload(4),
                Instruction::Drem,
                Instruction::Dadd,
                Instruction::Dreturn,
            ];
            let max_stack = instructions.max_stack(&pool)?;
            let method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack,
                    max_locals: 2048,
                    code: instructions,
                    exception_table: vec![],
                    attributes: vec![],
                }],
            };
            let cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            };
            let compiled = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert_compiled_windows_relocs(triple, &compiled)?;
        }

        // 3. Backedge safepoint loop + try/catch exception handler.
        {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class("WinAbiLoopExc")?;
            let exc_class = pool.add_class("java/lang/Exception")?;
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8("loopWithCatch")?;
            let desc_idx = pool.add_utf8("(I)I")?;
            let instructions = vec![
                Instruction::Iconst_0,    // 0
                Instruction::Istore_1,    // 1
                Instruction::Iload_0,     // 2
                Instruction::Ifeq(16),    // 3 -> 19
                Instruction::Iload_1,     // 6
                Instruction::Iload_0,     // 7
                Instruction::Idiv,        // 8 (throwing op inside try)
                Instruction::Istore_1,    // 9
                Instruction::Iinc(1, 1),  // 10
                Instruction::Iinc(0, -1), // 13
                Instruction::Goto(-14),   // 16 -> 2
                Instruction::Iload_1,     // 19
                Instruction::Ireturn,     // 20
                Instruction::Pop,         // 21 (catch handler)
                Instruction::Iconst_m1,   // 22
                Instruction::Ireturn,     // 23
            ];
            let method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 2,
                    max_locals: 2,
                    code: instructions,
                    exception_table: vec![ExceptionTableEntry {
                        range_pc: 2..19,
                        handler_pc: 21,
                        catch_type: exc_class,
                    }],
                    attributes: vec![],
                }],
            };
            let cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            };
            let compiled = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert_compiled_windows_relocs(triple, &compiled)?;
        }

        // 4. 128-bit SIMD `VectorSupport.binaryOp` preamble (SSE/AVX on Win64, NEON on WinARM64).
        {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class("jdk/internal/vm/vector/VectorSupport")?;
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8("binaryOp")?;
            let desc_idx = pool.add_utf8(
                "(ILjava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;ILjdk/internal/vm/vector/VectorSupport$VectorPayload;Ljdk/internal/vm/vector/VectorSupport$VectorPayload;Ljdk/internal/vm/vector/VectorSupport$VectorPayload;Ljdk/internal/vm/vector/VectorSupport$BinaryOperation;)Ljdk/internal/vm/vector/VectorSupport$VectorPayload;",
            )?;
            let instructions = vec![Instruction::Aconst_null, Instruction::Areturn];
            let method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 1,
                    max_locals: 9,
                    code: instructions,
                    exception_table: vec![],
                    attributes: vec![],
                }],
            };
            let cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            };
            let compiled = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert_compiled_windows_relocs(triple, &compiled)?;
        }

        Ok(())
    }

    fn assert_compiled_windows_relocs(triple: &str, compiled: &CompiledFastIr) -> Result<()> {
        assert!(compiled.code_bytes > 0, "{triple} emitted empty code");
        let code = compiled
            .module_ctx
            .compiled_code()
            .ok_or_else(|| InternalError(format!("{triple} compiled code missing")))?;
        for reloc in code.buffer.relocs() {
            // Inline probestack must never emit an external `__chkstk` libcall relocation.
            assert!(
                !matches!(
                    reloc.target,
                    RelocTarget::ExternalName(ExternalName::LibCall(LibCall::Probestack))
                ),
                "{triple} unexpectedly emitted external Probestack libcall relocation"
            );
            if triple.starts_with("x86_64") {
                // On Windows x64, high-entropy ASLR places JIT pages far beyond ±2 GiB from host
                // symbols. External references must never use un-veneered `Reloc::X86PCRel4`.
                if matches!(reloc.target, RelocTarget::ExternalName(_)) {
                    assert_ne!(
                        reloc.kind,
                        Reloc::X86PCRel4,
                        "x86_64 Windows external symbol must not use Reloc::X86PCRel4: {reloc:?}"
                    );
                }
                assert!(
                    matches!(
                        reloc.kind,
                        Reloc::Abs4
                            | Reloc::Abs8
                            | Reloc::X86PCRel4
                            | Reloc::X86CallPCRel4
                            | Reloc::X86CallPLTRel4
                            | Reloc::X86GOTPCRel4
                    ),
                    "unsupported x86_64 JIT relocation: {reloc:?}"
                );
            } else {
                assert!(
                    matches!(reloc.kind, Reloc::Abs4 | Reloc::Abs8 | Reloc::Arm64Call),
                    "unsupported aarch64 Windows JIT relocation: {reloc:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn compiles_and_verifies_for_windows_x64_abi() -> Result<()> {
        verify_windows_target_compilation("x86_64-pc-windows-msvc", true)
    }

    #[test]
    fn compiles_and_verifies_for_windows_arm64_abi() -> Result<()> {
        verify_windows_target_compilation("aarch64-pc-windows-msvc", false)
    }

    #[test]
    fn frame_depth_cost_scales_with_shadow_frame_size() {
        // Small frames cost 1 depth unit, preserving the full 512-call recursion budget.
        assert_eq!(frame_depth_cost(0, 0), 1);
        assert_eq!(frame_depth_cost(64, 8), 1);
        // Large 16 KiB shadow frames charge proportionally so recursion stays well below 1 MiB.
        assert!(frame_depth_cost(2048, 0) >= 8);
        assert!(frame_depth_cost(4096, 0) >= 16);
    }

    fn ir_fence_count(compiled: &CompiledFastIr) -> usize {
        let func = &compiled.module_ctx.func;
        let mut count = 0usize;
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                if func.dfg.insts[inst].opcode() == codegen::ir::Opcode::Fence {
                    count += 1;
                }
            }
        }
        count
    }

    fn build_init_class(
        class_name: &str,
        field_flags: Option<ristretto_classfile::FieldAccessFlags>,
    ) -> Result<ClassFile<'static>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(class_name)?;
        let code_idx = pool.add_utf8("Code")?;
        let init_name = pool.add_utf8("<init>")?;
        let init_desc = pool.add_utf8("()V")?;
        let mut fields = Vec::new();
        if let Some(flags) = field_flags {
            let f_name = pool.add_utf8("x")?;
            let f_desc = pool.add_utf8("I")?;
            fields.push(ristretto_classfile::Field {
                access_flags: flags,
                name_index: f_name,
                descriptor_index: f_desc,
                field_type: FieldType::Base(BaseType::Int),
                attributes: vec![],
            });
        }
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: init_name,
            descriptor_index: init_desc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 1,
                max_locals: 1,
                code: vec![Instruction::Return],
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        Ok(ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            fields,
            methods: vec![method],
            ..Default::default()
        })
    }

    struct SingleInitInliner {
        callee_cf: ClassFile<'static>,
        cp_idx: u16,
    }

    impl InlineProvider for SingleInitInliner {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            cp_index: u16,
            f: &mut crate::fast::InlineCalleeCallback<'_>,
        ) -> bool {
            if cp_index == self.cp_idx {
                f(
                    &self.callee_cf,
                    &self.callee_cf.methods[0],
                    0x3000,
                    0x4000,
                    InlineCalleeKind::Direct,
                    None,
                );
                return true;
            }
            false
        }
    }

    #[test]
    fn init_emits_final_field_freeze_fence_for_x64_and_aarch64() -> Result<()> {
        use ristretto_classfile::FieldAccessFlags;

        for triple in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
            let isa = windows_target_isa(triple)?;
            let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

            // 1. Class with instance `final` field: `<init>` MUST emit a freeze fence.
            let with_final = build_init_class(
                "WithFinal",
                Some(FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL),
            )?;
            let compiled_final = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &with_final,
                &with_final.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert!(
                ir_fence_count(&compiled_final) >= 1,
                "{triple}: <init> on class with final instance field must emit a Fence instruction"
            );

            // 2. Class without `final` fields: `<init>` should NOT emit a freeze fence.
            let without_final = build_init_class("WithoutFinal", Some(FieldAccessFlags::PRIVATE))?;
            let compiled_plain = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &without_final,
                &without_final.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert_eq!(
                ir_fence_count(&compiled_plain),
                0,
                "{triple}: <init> on class without final instance fields should not emit a Fence"
            );

            // 3. Class with ONLY a `static final` field: `<init>` should NOT emit a freeze fence.
            let static_final = build_init_class(
                "StaticFinalOnly",
                Some(FieldAccessFlags::STATIC | FieldAccessFlags::FINAL),
            )?;
            let compiled_static_final = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &static_final,
                &static_final.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )?;
            assert_eq!(
                ir_fence_count(&compiled_static_final),
                0,
                "{triple}: <init> on class with only static final fields should not emit a Fence"
            );

            // 4. Inlined `<init>` on class with instance `final` field MUST also emit a fence.
            let mut caller_pool = ConstantPool::default();
            let caller_cls = caller_pool.add_class("FactoryCaller")?;
            let target_cls = caller_pool.add_class("WithFinal")?;
            let init_ref = caller_pool.add_method_ref(target_cls, "<init>", "()V")?;
            let code_idx = caller_pool.add_utf8("Code")?;
            let m_name = caller_pool.add_utf8("callInit")?;
            let m_desc = caller_pool.add_utf8("(LWithFinal;)V")?;
            let caller_method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        Instruction::Aload_0,
                        Instruction::Invokespecial(init_ref),
                        Instruction::Return,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            };
            let caller_cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: caller_pool,
                this_class: caller_cls,
                methods: vec![caller_method],
                ..Default::default()
            };
            let inliner = SingleInitInliner {
                callee_cf: with_final,
                cp_idx: init_ref,
            };
            let compiled_inlined = compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &caller_cf,
                &caller_cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &inliner,
                None,
            )?;
            assert!(
                ir_fence_count(&compiled_inlined) >= 1,
                "{triple}: inlined <init> on class with final instance field must emit a Fence"
            );
        }
        Ok(())
    }

    fn ir_call_indirect_count(compiled: &CompiledFastIr) -> usize {
        let func = &compiled.module_ctx.func;
        let mut count = 0usize;
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                if func.dfg.insts[inst].opcode() == codegen::ir::Opcode::CallIndirect {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn tail_recursion_skips_methods_with_non_tail_calls_or_athrow() -> Result<()> {
        let isa = windows_target_isa("x86_64-pc-windows-msvc")?;
        let helpers = HelperDecls::for_target(CompileTarget::Native(isa.as_ref()))?;

        let compile_case = |extra: Option<Instruction>| -> Result<CompiledFastIr> {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class("TceGuard")?;
            let code_idx = pool.add_utf8("Code")?;
            let name_idx = pool.add_utf8("recurse")?;
            let desc_idx = pool.add_utf8("(I)I")?;
            let self_ref = pool.add_method_ref(this_class, "recurse", "(I)I")?;
            let helper_ref = pool.add_method_ref(this_class, "walk", "()I")?;
            // Byte offsets: 0:Iload_0(1B), 1:Ifne(3B), 4:base-case(2B or 4B), 6 or 8:Iload_0
            let branch_off = if matches!(extra, Some(Instruction::Invokestatic(_))) {
                7
            } else {
                5
            };
            let mut code = vec![Instruction::Iload_0, Instruction::Ifne(branch_off)];
            match extra {
                Some(Instruction::Invokestatic(_)) => {
                    code.push(Instruction::Invokestatic(helper_ref));
                    code.push(Instruction::Ireturn);
                }
                Some(Instruction::Athrow) => {
                    code.push(Instruction::Aconst_null);
                    code.push(Instruction::Athrow);
                }
                _ => {
                    code.push(Instruction::Iconst_0);
                    code.push(Instruction::Ireturn);
                }
            }
            code.push(Instruction::Iload_0);
            code.push(Instruction::Iconst_1);
            code.push(Instruction::Isub);
            code.push(Instruction::Invokestatic(self_ref));
            code.push(Instruction::Ireturn);

            let max_stack = code.max_stack(&pool)?;
            let mut method = Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![],
            };
            let max_locals = code.max_locals(&pool, &method)?;
            method.attributes.push(Attribute::Code {
                name_index: code_idx,
                max_stack,
                max_locals,
                code,
                exception_table: vec![],
                attributes: vec![],
            });
            let cf = ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                methods: vec![method],
                ..Default::default()
            };
            compile_to_ir_and_code(
                isa.as_ref(),
                &helpers,
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &NoInline,
                None,
            )
        };

        // 1. Pure tail self-recursion: eliminated into a loop (`0` indirect calls).
        let pure = compile_case(None)?;
        assert_eq!(ir_call_indirect_count(&pure), 0);

        // 2. Tail self-recursion with another observable call (`walk()`): NOT eliminated so
        //    stack walkers observe every recursive frame (both calls remain `CallIndirect`).
        let with_call = compile_case(Some(Instruction::Invokestatic(0)))?;
        assert_eq!(ir_call_indirect_count(&with_call), 2);

        // 3. Tail self-recursion with `athrow`: NOT eliminated so exception stack traces preserve
        //    every recursive frame (`recurse` remains a real `CallIndirect`).
        let with_athrow = compile_case(Some(Instruction::Athrow))?;
        assert_eq!(ir_call_indirect_count(&with_athrow), 1);
        Ok(())
    }
}
