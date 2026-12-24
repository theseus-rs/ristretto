//! Bytecode reachability, hot/cold region classification, purity, and partial early-return analysis.

use super::super::{
    EarlyReturnGuard, EarlyReturnGuardSource, InlineProvider, ResolvedIndyTarget, call_target_info,
};
use crate::fast::abi::FastFieldKind;
use crate::instruction::{CallTarget, call_signature, resolve_field_descriptor};
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, FieldType, Method, MethodAccessFlags,
};
use std::any::Any;
use std::sync::Arc;

/// Per-scope bytecode reachability and hot/cold region classification shared between
/// `precount_method` and `emit_bytecode_loop` so IC slot counts and dead-branch pruning stay in
/// exact lockstep.
pub(crate) struct BytecodeAnalysis {
    /// Whether instruction index `i` is reachable from entry (including via exception handlers)
    /// after folding compile-time constant `static final` primitive branches.
    pub(crate) reachable: Vec<bool>,
    /// Whether instruction index `i` is on a hot path: reachable without entering a `catch`
    /// handler AND able to reach a normal `*return` instruction (not a cold `athrow`-only tail).
    pub(crate) is_hot: Vec<bool>,
    /// Whether instruction index `i` can reach a normal `*return` instruction (`false` = cold
    /// `athrow`-only error tail that can never return normally).
    pub(crate) reaches_return: Vec<bool>,
    /// For a conditional branch immediately preceded by a constant-folded `getstatic` with no
    /// other incoming CFG edges, `Some(true)` means always taken and `Some(false)` means always
    /// fallthrough.
    pub(crate) folded_branch: Vec<Option<bool>>,
    /// Map from bytecode offset `bci` to instruction index for fast reachability lookup.
    pc_to_idx: AHashMap<usize, usize>,
    /// Count of reachable instructions (`reachable[i] == true`).
    pub(crate) live_insns: usize,
    /// Count of hot instructions (`is_hot[i] == true`).
    pub(crate) hot_insns: usize,
    /// Whether at least one reachable normal `*return` instruction exists.
    pub(crate) has_reachable_return: bool,
}

impl BytecodeAnalysis {
    #[inline]
    pub(crate) fn is_pc_reachable(&self, pc: usize) -> bool {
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
pub(crate) fn written_local_slots(instructions: &[Instruction]) -> AHashSet<usize> {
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
pub(crate) fn has_branch_to_zero(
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
pub(super) fn is_trivial_accessor(
    callee_code: &[Instruction],
    callee_exc_table: &[ExceptionTableEntry],
    callee_analysis: &BytecodeAnalysis,
) -> bool {
    callee_exc_table.is_empty()
        && callee_analysis.has_reachable_return
        && callee_analysis.hot_insns <= 20
        && callee_analysis.live_insns <= 80
        && !callee_code.iter().enumerate().any(|(i, ins)| {
            callee_analysis.is_hot[i]
                && (matches!(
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
                ) || (ins.branch_offsets().any(|off| off <= 0)
                    && callee_analysis.folded_branch[i] != Some(false)))
        })
}

pub(super) fn extract_inline_code(
    method: &Method,
) -> Option<(&[Instruction], &[ExceptionTableEntry])> {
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

pub(super) fn return_matches_instruction(ret_type: Option<&FieldType>, next: &Instruction) -> bool {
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
pub(super) fn is_direct_self_call(
    class_file: &ClassFile<'_>,
    method: &Method,
    target: CallTarget,
) -> bool {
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

/// Identifies bytecode offsets of instance `invokevirtual` / `invokeinterface` / `invokespecial`
/// calls whose receiver operand on the JVM stack is provably `this` (unmodified local slot `0`).
/// Compile-time concrete type knowledge for a local parameter or call-site argument.
#[derive(Clone, Debug)]
pub(super) enum KnownParamType {
    /// Mathematically proven exact non-null concrete runtime `type_id` (from `new C` or frozen
    /// `ConstantCallSite` `invokedynamic`, propagated strictly across unwritten parameter slots).
    Exact(u32),
    /// Speculative receiver `type_id` set (e.g. `this` inside a speculatively inlined callee).
    Speculative(Vec<u32>),
}

/// Concrete argument-type facts derived for a single call bytecode offset `bci`.
#[derive(Clone, Debug, Default)]
pub(super) struct CallSiteArgTypes {
    /// Known concrete type of the receiver (for `invokevirtual` / `invokeinterface` / `invokespecial`).
    pub(super) recv: Option<KnownParamType>,
    /// Map from callee local variable slot to known concrete type for inlined child specialization.
    pub(super) child_params: AHashMap<usize, KnownParamType>,
}

fn aload_slot(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Aload_0 => Some(0),
        Instruction::Aload_1 => Some(1),
        Instruction::Aload_2 => Some(2),
        Instruction::Aload_3 => Some(3),
        Instruction::Aload(i) => Some(usize::from(i)),
        Instruction::Aload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn astore_slot(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Astore_0 => Some(0),
        Instruction::Astore_1 => Some(1),
        Instruction::Astore_2 => Some(2),
        Instruction::Astore_3 => Some(3),
        Instruction::Astore(i) => Some(usize::from(i)),
        Instruction::Astore_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

/// Performs a fast intra-procedural forward stack/local flow pass to propagate proven exact
/// concrete types (`new C`, frozen `ConstantCallSite` `invokedynamic`, and immutable incoming
/// parameter types) to every call site in `instructions`.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "single-pass JVM stack simulator over all standard bytecode stack effects"
)]
pub(super) fn analyze_call_arg_types(
    constant_pool: &ristretto_classfile::ConstantPool<'_>,
    method: &Method,
    declaring_class_ptr: usize,
    declaring_method_ptr: usize,
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    inliner: &dyn InlineProvider,
    incoming_param_types: &AHashMap<usize, KnownParamType>,
) -> AHashMap<usize, CallSiteArgTypes> {
    let mut out: AHashMap<usize, CallSiteArgTypes> = AHashMap::default();
    let written = written_local_slots(instructions);
    let mut immutable_params: AHashMap<usize, KnownParamType> = AHashMap::default();
    // Seed immutable parameters whose declared Java type is a linked `final` concrete class
    // (e.g. `String`, `Integer`, `record` types) with their exact runtime `type_id`.
    if let Ok(desc) = constant_pool.try_get_utf8(method.descriptor_index)
        && let Ok((ps, _)) = FieldType::parse_method_descriptor(desc)
    {
        let mut slot = usize::from(!method.access_flags.contains(MethodAccessFlags::STATIC));
        for ft in &ps {
            if !written.contains(&slot)
                && matches!(ft, FieldType::Object(_) | FieldType::Array(_))
                && let Some((tid, _)) =
                    inliner.resolve_exact_type_id(declaring_class_ptr, &ft.descriptor())
                && tid != 0
            {
                immutable_params.insert(slot, KnownParamType::Exact(tid));
            }
            slot += match ft {
                FieldType::Base(BaseType::Long | BaseType::Double) => 2,
                _ => 1,
            };
        }
    }
    for (&slot, ty) in incoming_param_types {
        if !written.contains(&slot) {
            immutable_params.insert(slot, ty.clone());
        }
    }

    let mut incoming_targets: AHashSet<usize> = AHashSet::default();
    for (bci, ins) in Instruction::with_offsets(instructions) {
        for off in ins.branch_offsets() {
            if let Ok(target_pc) = usize::try_from(bci as i64 + i64::from(off)) {
                incoming_targets.insert(target_pc);
            }
        }
    }
    for entry in exception_table {
        incoming_targets.insert(usize::from(entry.handler_pc));
    }

    let mut stack: Vec<Option<KnownParamType>> = Vec::with_capacity(16);
    let mut block_locals: AHashMap<usize, KnownParamType> = AHashMap::default();

    for (bci, ins) in Instruction::with_offsets(instructions) {
        if bci != 0 && incoming_targets.contains(&bci) {
            stack.clear();
            block_locals.clear();
        }
        if let Some(target) = CallTarget::from_instruction(ins) {
            let Ok((ps, ret)) = call_signature(constant_pool, target) else {
                stack.clear();
                continue;
            };
            let (_, has_recv, _) = call_target_info(target);
            let mut arg_types: Vec<Option<KnownParamType>> = Vec::with_capacity(ps.len());
            for _ in 0..ps.len() {
                arg_types.push(stack.pop().flatten());
            }
            arg_types.reverse();
            let recv = if has_recv {
                stack.pop().flatten()
            } else {
                None
            };
            let mut child_params: AHashMap<usize, KnownParamType> = AHashMap::default();
            let mut slot = if has_recv {
                if let Some(rt) = &recv {
                    child_params.insert(0, rt.clone());
                }
                1usize
            } else {
                0usize
            };
            for (ft, ty_opt) in ps.iter().zip(arg_types) {
                if let Some(ty) = ty_opt
                    && matches!(ft, FieldType::Object(_) | FieldType::Array(_))
                {
                    child_params.insert(slot, ty);
                }
                slot += match ft {
                    FieldType::Base(BaseType::Long | BaseType::Double) => 2,
                    _ => 1,
                };
            }
            if recv.is_some() || !child_params.is_empty() {
                out.insert(bci, CallSiteArgTypes { recv, child_params });
            }
            if let Some(ret_ft) = ret {
                let exact = if matches!(ret_ft, FieldType::Object(_) | FieldType::Array(_)) {
                    inliner
                        .resolve_exact_type_id(declaring_class_ptr, &ret_ft.descriptor())
                        .and_then(|(tid, _)| (tid != 0).then_some(KnownParamType::Exact(tid)))
                } else {
                    None
                };
                stack.push(exact);
            }
            continue;
        }
        if let Some(slot) = aload_slot(ins) {
            let ty = immutable_params
                .get(&slot)
                .or_else(|| block_locals.get(&slot))
                .cloned();
            stack.push(ty);
            continue;
        }
        if let Some(slot) = astore_slot(ins) {
            let val = stack.pop().flatten();
            if written.contains(&slot) {
                if let Some(ty) = val {
                    block_locals.insert(slot, ty);
                } else {
                    block_locals.remove(&slot);
                }
            }
            continue;
        }
        match ins {
            Instruction::Invokedynamic(cp_idx) => {
                if let Ok((_, nat_idx)) = constant_pool.try_get_invoke_dynamic(*cp_idx)
                    && let Ok((_, desc_idx)) = constant_pool.try_get_name_and_type(*nat_idx)
                    && let Ok(desc) = constant_pool.try_get_utf8(*desc_idx)
                    && let Ok((ps, ret)) = FieldType::parse_method_descriptor(desc)
                {
                    let mut arg_types: Vec<Option<KnownParamType>> = Vec::with_capacity(ps.len());
                    for _ in 0..ps.len() {
                        arg_types.push(stack.pop().flatten());
                    }
                    arg_types.reverse();
                    let mut child_params: AHashMap<usize, KnownParamType> = AHashMap::default();
                    let mut slot = 0usize;
                    for (ft, ty_opt) in ps.iter().zip(arg_types) {
                        if let Some(ty) = ty_opt
                            && matches!(ft, FieldType::Object(_) | FieldType::Array(_))
                        {
                            child_params.insert(slot, ty);
                        }
                        slot += match ft {
                            FieldType::Base(BaseType::Long | BaseType::Double) => 2,
                            _ => 1,
                        };
                    }
                    if !child_params.is_empty() {
                        out.insert(
                            bci,
                            CallSiteArgTypes {
                                recv: None,
                                child_params,
                            },
                        );
                    }
                    if ret.is_some() {
                        let exact_tid = inliner
                            .resolve_indy_site(declaring_class_ptr, declaring_method_ptr, bci)
                            .and_then(|t| match t {
                                ResolvedIndyTarget::Construct { alloc_info, .. }
                                    if alloc_info.type_id != 0 =>
                                {
                                    Some(alloc_info.type_id)
                                }
                                ResolvedIndyTarget::ConstantObject { type_id, .. }
                                    if type_id != 0 =>
                                {
                                    Some(type_id)
                                }
                                _ => None,
                            });
                        stack.push(exact_tid.map(KnownParamType::Exact));
                    }
                } else {
                    stack.clear();
                }
            }
            Instruction::Checkcast(cp_idx) => {
                // `checkcast` preserves an already-known exact runtime type, and refines an
                // unknown reference to `Exact(tid)` when the target is a `final` concrete class.
                if let Some(top @ None) = stack.last_mut()
                    && let Some(tc) =
                        inliner.resolve_type_check_target(declaring_class_ptr, *cp_idx)
                    && tc.is_exact_iff
                    && tc.target_type_id != 0
                {
                    *top = Some(KnownParamType::Exact(tc.target_type_id));
                }
            }
            Instruction::Nop | Instruction::Iinc(_, _) | Instruction::Iinc_w(_, _) => {}
            Instruction::Dup => {
                let top = stack.last().cloned().flatten();
                stack.push(top);
            }
            Instruction::Dup_x1 => {
                let v1 = stack.pop().flatten();
                let v2 = stack.pop().flatten();
                stack.push(v1.clone());
                stack.push(v2);
                stack.push(v1);
            }
            Instruction::Swap => {
                let len = stack.len();
                if len >= 2 {
                    stack.swap(len - 1, len - 2);
                } else if len == 1 {
                    // When the abstract stack was cleared at an earlier merge, swapping the single
                    // known top element with an unknown value underneath moves the unknown value
                    // onto the top of stack (`[known] -> [known, None]`).
                    stack.push(None);
                }
            }
            Instruction::Iload_0
            | Instruction::Iload_1
            | Instruction::Iload_2
            | Instruction::Iload_3
            | Instruction::Iload(_)
            | Instruction::Iload_w(_)
            | Instruction::Lload_0
            | Instruction::Lload_1
            | Instruction::Lload_2
            | Instruction::Lload_3
            | Instruction::Lload(_)
            | Instruction::Lload_w(_)
            | Instruction::Fload_0
            | Instruction::Fload_1
            | Instruction::Fload_2
            | Instruction::Fload_3
            | Instruction::Fload(_)
            | Instruction::Fload_w(_)
            | Instruction::Dload_0
            | Instruction::Dload_1
            | Instruction::Dload_2
            | Instruction::Dload_3
            | Instruction::Dload(_)
            | Instruction::Dload_w(_)
            | Instruction::Aconst_null
            | Instruction::Iconst_m1
            | Instruction::Iconst_0
            | Instruction::Iconst_1
            | Instruction::Iconst_2
            | Instruction::Iconst_3
            | Instruction::Iconst_4
            | Instruction::Iconst_5
            | Instruction::Lconst_0
            | Instruction::Lconst_1
            | Instruction::Fconst_0
            | Instruction::Fconst_1
            | Instruction::Fconst_2
            | Instruction::Dconst_0
            | Instruction::Dconst_1
            | Instruction::Bipush(_)
            | Instruction::Sipush(_)
            | Instruction::Ldc2_w(_)
            | Instruction::New(_) => {
                stack.push(None);
            }
            Instruction::Ldc(cp_idx) => {
                let exact = inliner
                    .resolve_const_object(declaring_class_ptr, u16::from(*cp_idx))
                    .and_then(|(_, tid, _)| (tid != 0).then_some(KnownParamType::Exact(tid)));
                stack.push(exact);
            }
            Instruction::Ldc_w(cp_idx) => {
                let exact = inliner
                    .resolve_const_object(declaring_class_ptr, *cp_idx)
                    .and_then(|(_, tid, _)| (tid != 0).then_some(KnownParamType::Exact(tid)));
                stack.push(exact);
            }
            Instruction::Getstatic(cp_idx) => {
                let exact = constant_pool
                    .try_get_field_ref(*cp_idx)
                    .ok()
                    .and_then(|(_, nat_idx)| constant_pool.try_get_name_and_type(*nat_idx).ok())
                    .and_then(|(_, desc_idx)| constant_pool.try_get_utf8(*desc_idx).ok())
                    .and_then(|desc| {
                        inliner.resolve_exact_type_id(declaring_class_ptr, &desc.to_str_lossy())
                    })
                    .map(|(tid, _)| KnownParamType::Exact(tid));
                stack.push(exact);
            }
            Instruction::Pop
            | Instruction::Putstatic(_)
            | Instruction::Istore_0
            | Instruction::Istore_1
            | Instruction::Istore_2
            | Instruction::Istore_3
            | Instruction::Istore(_)
            | Instruction::Istore_w(_)
            | Instruction::Lstore_0
            | Instruction::Lstore_1
            | Instruction::Lstore_2
            | Instruction::Lstore_3
            | Instruction::Lstore(_)
            | Instruction::Lstore_w(_)
            | Instruction::Fstore_0
            | Instruction::Fstore_1
            | Instruction::Fstore_2
            | Instruction::Fstore_3
            | Instruction::Fstore(_)
            | Instruction::Fstore_w(_)
            | Instruction::Dstore_0
            | Instruction::Dstore_1
            | Instruction::Dstore_2
            | Instruction::Dstore_3
            | Instruction::Dstore(_)
            | Instruction::Dstore_w(_)
            | Instruction::Ifeq(_)
            | Instruction::Ifne(_)
            | Instruction::Iflt(_)
            | Instruction::Ifge(_)
            | Instruction::Ifgt(_)
            | Instruction::Ifle(_)
            | Instruction::Ifnull(_)
            | Instruction::Ifnonnull(_)
            | Instruction::Monitorenter
            | Instruction::Monitorexit => {
                stack.pop();
            }
            Instruction::Getfield(cp_idx) => {
                stack.pop();
                let exact = constant_pool
                    .try_get_field_ref(*cp_idx)
                    .ok()
                    .and_then(|(_, nat_idx)| constant_pool.try_get_name_and_type(*nat_idx).ok())
                    .and_then(|(_, desc_idx)| constant_pool.try_get_utf8(*desc_idx).ok())
                    .and_then(|desc| {
                        inliner.resolve_exact_type_id(declaring_class_ptr, &desc.to_str_lossy())
                    })
                    .map(|(tid, _)| KnownParamType::Exact(tid));
                stack.push(exact);
            }
            Instruction::Arraylength
            | Instruction::I2l
            | Instruction::I2f
            | Instruction::I2d
            | Instruction::L2i
            | Instruction::L2f
            | Instruction::L2d
            | Instruction::F2i
            | Instruction::F2l
            | Instruction::F2d
            | Instruction::D2i
            | Instruction::D2l
            | Instruction::D2f
            | Instruction::I2b
            | Instruction::I2c
            | Instruction::I2s
            | Instruction::Ineg
            | Instruction::Lneg
            | Instruction::Fneg
            | Instruction::Dneg
            | Instruction::Newarray(_)
            | Instruction::Anewarray(_)
            | Instruction::Instanceof(_) => {
                stack.pop();
                stack.push(None);
            }
            Instruction::Iadd
            | Instruction::Ladd
            | Instruction::Fadd
            | Instruction::Dadd
            | Instruction::Isub
            | Instruction::Lsub
            | Instruction::Fsub
            | Instruction::Dsub
            | Instruction::Imul
            | Instruction::Lmul
            | Instruction::Fmul
            | Instruction::Dmul
            | Instruction::Idiv
            | Instruction::Ldiv
            | Instruction::Fdiv
            | Instruction::Ddiv
            | Instruction::Irem
            | Instruction::Lrem
            | Instruction::Frem
            | Instruction::Drem
            | Instruction::Ishl
            | Instruction::Lshl
            | Instruction::Ishr
            | Instruction::Lshr
            | Instruction::Iushr
            | Instruction::Lushr
            | Instruction::Iand
            | Instruction::Land
            | Instruction::Ior
            | Instruction::Lor
            | Instruction::Ixor
            | Instruction::Lxor
            | Instruction::Lcmp
            | Instruction::Fcmpl
            | Instruction::Fcmpg
            | Instruction::Dcmpl
            | Instruction::Dcmpg
            | Instruction::Iaload
            | Instruction::Laload
            | Instruction::Faload
            | Instruction::Daload
            | Instruction::Aaload
            | Instruction::Baload
            | Instruction::Caload
            | Instruction::Saload => {
                stack.pop();
                stack.pop();
                stack.push(None);
            }
            Instruction::Putfield(_)
            | Instruction::If_icmpeq(_)
            | Instruction::If_icmpne(_)
            | Instruction::If_icmplt(_)
            | Instruction::If_icmpge(_)
            | Instruction::If_icmpgt(_)
            | Instruction::If_icmple(_)
            | Instruction::If_acmpeq(_)
            | Instruction::If_acmpne(_) => {
                stack.pop();
                stack.pop();
            }
            Instruction::Iastore
            | Instruction::Lastore
            | Instruction::Fastore
            | Instruction::Dastore
            | Instruction::Aastore
            | Instruction::Bastore
            | Instruction::Castore
            | Instruction::Sastore => {
                stack.pop();
                stack.pop();
                stack.pop();
            }
            _ => {
                stack.clear();
            }
        }
    }
    out
}

pub(super) fn find_this_receiver_call_bcis(
    constant_pool: &ristretto_classfile::ConstantPool<'_>,
    method: &Method,
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
) -> AHashSet<usize> {
    let mut bcis = AHashSet::default();
    if method.access_flags.contains(MethodAccessFlags::STATIC) {
        return bcis;
    }
    if written_local_slots(instructions).contains(&0) {
        return bcis;
    }
    let mut incoming_targets: AHashSet<usize> = AHashSet::default();
    for (bci, ins) in Instruction::with_offsets(instructions) {
        for off in ins.branch_offsets() {
            if let Ok(target_pc) = usize::try_from(bci as i64 + i64::from(off)) {
                incoming_targets.insert(target_pc);
            }
        }
    }
    for entry in exception_table {
        incoming_targets.insert(usize::from(entry.handler_pc));
    }

    let mut stack: Vec<bool> = Vec::with_capacity(16);
    for (bci, ins) in Instruction::with_offsets(instructions) {
        if bci != 0 && incoming_targets.contains(&bci) {
            stack.clear();
        }
        if let Some(target) = CallTarget::from_instruction(ins) {
            let Ok((ps, ret)) = call_signature(constant_pool, target) else {
                stack.clear();
                continue;
            };
            let (_, has_recv, _) = call_target_info(target);
            for _ in 0..ps.len() {
                stack.pop();
            }
            if has_recv {
                let recv_is_this = stack.pop().unwrap_or(false);
                if recv_is_this {
                    bcis.insert(bci);
                }
            }
            if ret.is_some() {
                stack.push(false);
            }
            continue;
        }
        match ins {
            Instruction::Aload_0 | Instruction::Aload(0) | Instruction::Aload_w(0) => {
                stack.push(true);
            }
            Instruction::Aload_1
            | Instruction::Aload_2
            | Instruction::Aload_3
            | Instruction::Aload(_)
            | Instruction::Aload_w(_)
            | Instruction::Iload_0
            | Instruction::Iload_1
            | Instruction::Iload_2
            | Instruction::Iload_3
            | Instruction::Iload(_)
            | Instruction::Iload_w(_)
            | Instruction::Lload_0
            | Instruction::Lload_1
            | Instruction::Lload_2
            | Instruction::Lload_3
            | Instruction::Lload(_)
            | Instruction::Lload_w(_)
            | Instruction::Fload_0
            | Instruction::Fload_1
            | Instruction::Fload_2
            | Instruction::Fload_3
            | Instruction::Fload(_)
            | Instruction::Fload_w(_)
            | Instruction::Dload_0
            | Instruction::Dload_1
            | Instruction::Dload_2
            | Instruction::Dload_3
            | Instruction::Dload(_)
            | Instruction::Dload_w(_)
            | Instruction::Aconst_null
            | Instruction::Iconst_m1
            | Instruction::Iconst_0
            | Instruction::Iconst_1
            | Instruction::Iconst_2
            | Instruction::Iconst_3
            | Instruction::Iconst_4
            | Instruction::Iconst_5
            | Instruction::Lconst_0
            | Instruction::Lconst_1
            | Instruction::Fconst_0
            | Instruction::Fconst_1
            | Instruction::Fconst_2
            | Instruction::Dconst_0
            | Instruction::Dconst_1
            | Instruction::Bipush(_)
            | Instruction::Sipush(_)
            | Instruction::Ldc(_)
            | Instruction::Ldc_w(_)
            | Instruction::Ldc2_w(_)
            | Instruction::New(_)
            | Instruction::Getstatic(_) => {
                stack.push(false);
            }
            Instruction::Dup => {
                let top = stack.last().copied().unwrap_or(false);
                stack.push(top);
            }
            Instruction::Pop
            | Instruction::Putstatic(_)
            | Instruction::Istore_0
            | Instruction::Istore_1
            | Instruction::Istore_2
            | Instruction::Istore_3
            | Instruction::Istore(_)
            | Instruction::Istore_w(_)
            | Instruction::Lstore_0
            | Instruction::Lstore_1
            | Instruction::Lstore_2
            | Instruction::Lstore_3
            | Instruction::Lstore(_)
            | Instruction::Lstore_w(_)
            | Instruction::Fstore_0
            | Instruction::Fstore_1
            | Instruction::Fstore_2
            | Instruction::Fstore_3
            | Instruction::Fstore(_)
            | Instruction::Fstore_w(_)
            | Instruction::Dstore_0
            | Instruction::Dstore_1
            | Instruction::Dstore_2
            | Instruction::Dstore_3
            | Instruction::Dstore(_)
            | Instruction::Dstore_w(_)
            | Instruction::Astore_0
            | Instruction::Astore_1
            | Instruction::Astore_2
            | Instruction::Astore_3
            | Instruction::Astore(_)
            | Instruction::Astore_w(_)
            | Instruction::Ifeq(_)
            | Instruction::Ifne(_)
            | Instruction::Iflt(_)
            | Instruction::Ifge(_)
            | Instruction::Ifgt(_)
            | Instruction::Ifle(_)
            | Instruction::Ifnull(_)
            | Instruction::Ifnonnull(_)
            | Instruction::Monitorenter
            | Instruction::Monitorexit => {
                stack.pop();
            }
            Instruction::Getfield(_)
            | Instruction::Arraylength
            | Instruction::I2l
            | Instruction::I2f
            | Instruction::I2d
            | Instruction::L2i
            | Instruction::L2f
            | Instruction::L2d
            | Instruction::F2i
            | Instruction::F2l
            | Instruction::F2d
            | Instruction::D2i
            | Instruction::D2l
            | Instruction::D2f
            | Instruction::I2b
            | Instruction::I2c
            | Instruction::I2s
            | Instruction::Ineg
            | Instruction::Lneg
            | Instruction::Fneg
            | Instruction::Dneg
            | Instruction::Newarray(_)
            | Instruction::Anewarray(_)
            | Instruction::Checkcast(_)
            | Instruction::Instanceof(_) => {
                stack.pop();
                stack.push(false);
            }
            Instruction::Iadd
            | Instruction::Ladd
            | Instruction::Fadd
            | Instruction::Dadd
            | Instruction::Isub
            | Instruction::Lsub
            | Instruction::Fsub
            | Instruction::Dsub
            | Instruction::Imul
            | Instruction::Lmul
            | Instruction::Fmul
            | Instruction::Dmul
            | Instruction::Idiv
            | Instruction::Ldiv
            | Instruction::Fdiv
            | Instruction::Ddiv
            | Instruction::Irem
            | Instruction::Lrem
            | Instruction::Frem
            | Instruction::Drem
            | Instruction::Ishl
            | Instruction::Lshl
            | Instruction::Ishr
            | Instruction::Lshr
            | Instruction::Iushr
            | Instruction::Lushr
            | Instruction::Iand
            | Instruction::Land
            | Instruction::Ior
            | Instruction::Lor
            | Instruction::Ixor
            | Instruction::Lxor
            | Instruction::Lcmp
            | Instruction::Fcmpl
            | Instruction::Fcmpg
            | Instruction::Dcmpl
            | Instruction::Dcmpg
            | Instruction::Iaload
            | Instruction::Laload
            | Instruction::Faload
            | Instruction::Daload
            | Instruction::Aaload
            | Instruction::Baload
            | Instruction::Caload
            | Instruction::Saload => {
                stack.pop();
                stack.pop();
                stack.push(false);
            }
            Instruction::Putfield(_)
            | Instruction::If_icmpeq(_)
            | Instruction::If_icmpne(_)
            | Instruction::If_icmplt(_)
            | Instruction::If_icmpge(_)
            | Instruction::If_icmpgt(_)
            | Instruction::If_icmple(_)
            | Instruction::If_acmpeq(_)
            | Instruction::If_acmpne(_) => {
                stack.pop();
                stack.pop();
            }
            Instruction::Iastore
            | Instruction::Lastore
            | Instruction::Fastore
            | Instruction::Dastore
            | Instruction::Aastore
            | Instruction::Bastore
            | Instruction::Castore
            | Instruction::Sastore => {
                stack.pop();
                stack.pop();
                stack.pop();
            }
            Instruction::Nop | Instruction::Iinc(_, _) | Instruction::Iinc_w(_, _) => {}
            _ => {
                stack.clear();
            }
        }
    }
    bcis
}

/// Returns `true` when `callee_method` is statically guaranteed to perform zero allocations,
/// zero GC safepoints, zero calls, zero monitors, zero reference writes, and zero exceptions
/// for any non-null receiver (`this`), allowing callers to invoke it as a direct bundled Wasm
/// `call` with zero shadow-frame spilling, zero `call_depth` accounting, and zero pending
/// exception checks.
#[expect(
    clippy::too_many_arguments,
    reason = "pure bundled-callee verifier inspects pre-analyzed bytecode, exception table, and inline provider"
)]
pub(super) fn is_pure_gc_free_nothrow(
    callee_cf: &ClassFile<'_>,
    callee_method: &Method,
    callee_class_ptr: usize,
    callee_code: &[Instruction],
    callee_exc_table: &[ExceptionTableEntry],
    callee_analysis: &BytecodeAnalysis,
    callee_has_loop: bool,
    inliner: &dyn InlineProvider,
) -> bool {
    if callee_method
        .access_flags
        .contains(MethodAccessFlags::SYNCHRONIZED)
        || !callee_exc_table.is_empty()
        || callee_has_loop
        || !callee_analysis.has_reachable_return
    {
        return false;
    }
    let is_static = callee_method
        .access_flags
        .contains(MethodAccessFlags::STATIC);
    let cp = &callee_cf.constant_pool;
    for (idx, ins) in callee_code.iter().enumerate() {
        if !callee_analysis.reachable[idx] {
            continue;
        }
        match ins {
            Instruction::Nop
            | Instruction::Iconst_m1
            | Instruction::Iconst_0
            | Instruction::Iconst_1
            | Instruction::Iconst_2
            | Instruction::Iconst_3
            | Instruction::Iconst_4
            | Instruction::Iconst_5
            | Instruction::Lconst_0
            | Instruction::Lconst_1
            | Instruction::Fconst_0
            | Instruction::Fconst_1
            | Instruction::Fconst_2
            | Instruction::Dconst_0
            | Instruction::Dconst_1
            | Instruction::Bipush(_)
            | Instruction::Sipush(_)
            | Instruction::Iload(_)
            | Instruction::Iload_0
            | Instruction::Iload_1
            | Instruction::Iload_2
            | Instruction::Iload_3
            | Instruction::Lload(_)
            | Instruction::Lload_0
            | Instruction::Lload_1
            | Instruction::Lload_2
            | Instruction::Lload_3
            | Instruction::Fload(_)
            | Instruction::Fload_0
            | Instruction::Fload_1
            | Instruction::Fload_2
            | Instruction::Fload_3
            | Instruction::Dload(_)
            | Instruction::Dload_0
            | Instruction::Dload_1
            | Instruction::Dload_2
            | Instruction::Dload_3
            | Instruction::Iload_w(_)
            | Instruction::Lload_w(_)
            | Instruction::Fload_w(_)
            | Instruction::Dload_w(_)
            | Instruction::Istore(_)
            | Instruction::Istore_0
            | Instruction::Istore_1
            | Instruction::Istore_2
            | Instruction::Istore_3
            | Instruction::Lstore(_)
            | Instruction::Lstore_0
            | Instruction::Lstore_1
            | Instruction::Lstore_2
            | Instruction::Lstore_3
            | Instruction::Fstore(_)
            | Instruction::Fstore_0
            | Instruction::Fstore_1
            | Instruction::Fstore_2
            | Instruction::Fstore_3
            | Instruction::Dstore(_)
            | Instruction::Dstore_0
            | Instruction::Dstore_1
            | Instruction::Dstore_2
            | Instruction::Dstore_3
            | Instruction::Istore_w(_)
            | Instruction::Lstore_w(_)
            | Instruction::Fstore_w(_)
            | Instruction::Dstore_w(_)
            | Instruction::Pop
            | Instruction::Pop2
            | Instruction::Dup
            | Instruction::Dup_x1
            | Instruction::Dup_x2
            | Instruction::Dup2
            | Instruction::Dup2_x1
            | Instruction::Dup2_x2
            | Instruction::Swap
            | Instruction::Iadd
            | Instruction::Ladd
            | Instruction::Fadd
            | Instruction::Dadd
            | Instruction::Isub
            | Instruction::Lsub
            | Instruction::Fsub
            | Instruction::Dsub
            | Instruction::Imul
            | Instruction::Lmul
            | Instruction::Fmul
            | Instruction::Dmul
            | Instruction::Fdiv
            | Instruction::Ddiv
            | Instruction::Frem
            | Instruction::Drem
            | Instruction::Ineg
            | Instruction::Lneg
            | Instruction::Fneg
            | Instruction::Dneg
            | Instruction::Ishl
            | Instruction::Lshl
            | Instruction::Ishr
            | Instruction::Lshr
            | Instruction::Iushr
            | Instruction::Lushr
            | Instruction::Iand
            | Instruction::Land
            | Instruction::Ior
            | Instruction::Lor
            | Instruction::Ixor
            | Instruction::Lxor
            | Instruction::Iinc(_, _)
            | Instruction::Iinc_w(_, _)
            | Instruction::I2l
            | Instruction::I2f
            | Instruction::I2d
            | Instruction::L2i
            | Instruction::L2f
            | Instruction::L2d
            | Instruction::F2i
            | Instruction::F2l
            | Instruction::F2d
            | Instruction::D2i
            | Instruction::D2l
            | Instruction::D2f
            | Instruction::I2b
            | Instruction::I2c
            | Instruction::I2s
            | Instruction::Lcmp
            | Instruction::Fcmpl
            | Instruction::Fcmpg
            | Instruction::Dcmpl
            | Instruction::Dcmpg
            | Instruction::Ifeq(_)
            | Instruction::Ifne(_)
            | Instruction::Iflt(_)
            | Instruction::Ifge(_)
            | Instruction::Ifgt(_)
            | Instruction::Ifle(_)
            | Instruction::If_icmpeq(_)
            | Instruction::If_icmpne(_)
            | Instruction::If_icmplt(_)
            | Instruction::If_icmpge(_)
            | Instruction::If_icmpgt(_)
            | Instruction::If_icmple(_)
            | Instruction::Goto(_)
            | Instruction::Goto_w(_)
            | Instruction::Tableswitch { .. }
            | Instruction::Lookupswitch { .. }
            | Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Return => {}
            // Allow `aload_0` on instance methods: because no other reference loads, stores,
            // or `aconst_null` are permitted, every reference value in the method is non-null `this`.
            Instruction::Aload_0 | Instruction::Aload(0) | Instruction::Aload_w(0)
                if !is_static => {}
            Instruction::Ldc(cp_idx) => {
                if !matches!(
                    cp.get(u16::from(*cp_idx)),
                    Some(Constant::Integer(_) | Constant::Float(_))
                ) {
                    return false;
                }
            }
            Instruction::Ldc_w(cp_idx) => {
                if !matches!(
                    cp.get(*cp_idx),
                    Some(Constant::Integer(_) | Constant::Float(_))
                ) {
                    return false;
                }
            }
            Instruction::Ldc2_w(cp_idx) => {
                if !matches!(
                    cp.get(*cp_idx),
                    Some(Constant::Long(_) | Constant::Double(_))
                ) {
                    return false;
                }
            }
            Instruction::Getfield(cp_idx) | Instruction::Putfield(cp_idx) if !is_static => {
                let Some(resolved) = inliner.resolve_instance_field(callee_class_ptr, *cp_idx)
                else {
                    return false;
                };
                if resolved.field_kind == FastFieldKind::Reference {
                    return false;
                }
            }
            Instruction::Getstatic(cp_idx) => {
                if inliner
                    .resolve_static_field(callee_class_ptr, *cp_idx)
                    .is_none()
                {
                    return false;
                }
                let Some(Constant::FieldRef {
                    name_and_type_index,
                    ..
                }) = cp.get(*cp_idx)
                else {
                    return false;
                };
                let Ok((_, desc_idx)) = cp.try_get_name_and_type(*name_and_type_index) else {
                    return false;
                };
                let Ok(desc) = cp.try_get_utf8(*desc_idx) else {
                    return false;
                };
                if matches!(desc.as_bytes().first(), None | Some(b'L' | b'[')) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

type EarlyReturnGuardsResult = (Vec<EarlyReturnGuard>, Vec<Arc<dyn Any + Send + Sync>>);

const MAX_EARLY_RETURN_GUARDS: usize = 8;
const MAX_EARLY_RETURN_SEARCH_STEPS: usize = 24;

#[expect(clippy::too_many_arguments)]
fn search_early_return_guards(
    cur_idx_in: usize,
    callee_cf: &ClassFile<'_>,
    callee_class_ptr: usize,
    callee_code: &[Instruction],
    has_recv: bool,
    param_slots: &[(u16, usize, bool, bool)],
    inliner: &dyn InlineProvider,
    resolve_branch_target: &dyn Fn(usize) -> Option<usize>,
    guards: &mut Vec<EarlyReturnGuard>,
    owners: &mut Vec<Arc<dyn Any + Send + Sync>>,
    steps: &mut usize,
) -> bool {
    let mut cur_idx = cur_idx_in;
    for _ in 0..4 {
        let Some(ins) = callee_code.get(cur_idx) else {
            return false;
        };
        if matches!(ins, Instruction::Goto(_) | Instruction::Goto_w(_)) {
            let Some(next) = resolve_branch_target(cur_idx) else {
                return false;
            };
            cur_idx = next;
        } else {
            break;
        }
    }
    if *steps >= MAX_EARLY_RETURN_SEARCH_STEPS {
        return false;
    }
    *steps += 1;

    let Some(first) = callee_code.get(cur_idx) else {
        return false;
    };
    if matches!(first, Instruction::Return) {
        return !guards.is_empty();
    }
    if guards.len() >= MAX_EARLY_RETURN_GUARDS {
        return false;
    }

    // Match pure guard source: `aload_0; getfield`, `getstatic`, or parameter `aload`/`iload`.
    let mut const_val: Option<u64> = None;
    let mut new_owner: Option<Arc<dyn Any + Send + Sync>> = None;
    let (source_opt, is_ref, branch_idx) = if has_recv
        && matches!(
            first,
            Instruction::Aload_0 | Instruction::Aload(0) | Instruction::Aload_w(0)
        )
        && let Some(Instruction::Getfield(field_cp)) = callee_code.get(cur_idx + 1)
    {
        let Some(resolved) = inliner.resolve_instance_field(callee_class_ptr, *field_cp) else {
            return false;
        };
        if resolved.is_volatile {
            return false;
        }
        let is_ref = match resolved.field_kind {
            FastFieldKind::Reference => true,
            FastFieldKind::Boolean
            | FastFieldKind::Byte
            | FastFieldKind::Char
            | FastFieldKind::Short
            | FastFieldKind::Int => false,
            FastFieldKind::Long | FastFieldKind::Float | FastFieldKind::Double => {
                return false;
            }
        };
        new_owner = resolved.owner;
        (
            Some(EarlyReturnGuardSource::ThisField {
                byte_offset: resolved.byte_offset,
                kind: resolved.field_kind,
            }),
            is_ref,
            cur_idx + 2,
        )
    } else if let Instruction::Getstatic(field_cp) = first {
        let Some(resolved) = inliner.resolve_static_field(callee_class_ptr, *field_cp) else {
            return false;
        };
        if resolved.is_volatile {
            return false;
        }
        let Ok(field_desc) = resolve_field_descriptor(&callee_cf.constant_pool, *field_cp) else {
            return false;
        };
        let is_ref = match field_desc.as_bytes().first().copied() {
            Some(b'L' | b'[') => true,
            Some(b'Z' | b'B' | b'C' | b'S' | b'I') => false,
            _ => return false,
        };
        if let Some(bits) = resolved.constant_bits {
            const_val = Some(bits);
            (None, is_ref, cur_idx + 1)
        } else {
            new_owner = resolved.owner;
            (
                Some(EarlyReturnGuardSource::StaticField {
                    cell_ptr: resolved.cell_ptr,
                    is_ref,
                }),
                is_ref,
                cur_idx + 1,
            )
        }
    } else {
        let load_slot = match *first {
            Instruction::Aload_0 => Some((0u16, true)),
            Instruction::Aload_1 => Some((1u16, true)),
            Instruction::Aload_2 => Some((2u16, true)),
            Instruction::Aload_3 => Some((3u16, true)),
            Instruction::Aload(s) => Some((u16::from(s), true)),
            Instruction::Aload_w(s) => Some((s, true)),
            Instruction::Iload_0 => Some((0u16, false)),
            Instruction::Iload_1 => Some((1u16, false)),
            Instruction::Iload_2 => Some((2u16, false)),
            Instruction::Iload_3 => Some((3u16, false)),
            Instruction::Iload(s) => Some((u16::from(s), false)),
            Instruction::Iload_w(s) => Some((s, false)),
            _ => None,
        };
        let Some((slot, want_ref)) = load_slot else {
            return false;
        };
        let Some(&(_, arg_index, p_is_ref, p_is_int)) =
            param_slots.iter().find(|&&(s, _, _, _)| s == slot)
        else {
            return false;
        };
        if (want_ref && !p_is_ref) || (!want_ref && !p_is_int) {
            return false;
        }
        (
            Some(EarlyReturnGuardSource::Arg {
                arg_index,
                is_ref: want_ref,
            }),
            want_ref,
            cur_idx + 1,
        )
    };

    let Some(branch_ins) = callee_code.get(branch_idx) else {
        return false;
    };
    let taken_is_zero = match (is_ref, branch_ins) {
        (true, Instruction::Ifnull(_)) | (false, Instruction::Ifeq(_)) => true,
        (true, Instruction::Ifnonnull(_)) | (false, Instruction::Ifne(_)) => false,
        _ => return false,
    };
    let taken_idx = resolve_branch_target(branch_idx);
    let fallthrough_idx = (branch_idx + 1 < callee_code.len()).then_some(branch_idx + 1);

    if let Some(bits) = const_val {
        let take = (bits == 0) == taken_is_zero;
        let Some(next_idx) = (if take { taken_idx } else { fallthrough_idx }) else {
            return false;
        };
        return search_early_return_guards(
            next_idx,
            callee_cf,
            callee_class_ptr,
            callee_code,
            has_recv,
            param_slots,
            inliner,
            resolve_branch_target,
            guards,
            owners,
            steps,
        );
    }

    let Some(source) = source_opt else {
        return false;
    };
    let saved_owners = owners.len();
    if let Some(o) = new_owner {
        owners.push(o);
    }
    for (edge_idx, fast_if_zero) in [
        (taken_idx, taken_is_zero),
        (fallthrough_idx, !taken_is_zero),
    ] {
        if let Some(next_idx) = edge_idx {
            guards.push(EarlyReturnGuard {
                source,
                fast_if_zero,
            });
            if search_early_return_guards(
                next_idx,
                callee_cf,
                callee_class_ptr,
                callee_code,
                has_recv,
                param_slots,
                inliner,
                resolve_branch_target,
                guards,
                owners,
                steps,
            ) {
                return true;
            }
            guards.pop();
        }
    }
    owners.truncate(saved_owners);
    false
}

/// Extracts a pure side-effect-free chain of 1..=8 strictly-forward entry guards leading directly
/// to `Instruction::Return` from a non-synchronized, exception-handler-free `void` callee.
///
/// When all guards hold at runtime, the call can be skipped inline with zero call/frame overhead,
/// falling back to a cold `CallIc` invocation only when a guard fails (e.g., dirty/hook/listener
/// flags that are almost always `null`/`0`).
pub(super) fn extract_partial_early_return_guards(
    callee_cf: &ClassFile<'_>,
    callee_method: &Method,
    callee_class_ptr: usize,
    callee_code: &[Instruction],
    callee_exc_table: &[ExceptionTableEntry],
    has_recv: bool,
    inliner: &dyn InlineProvider,
) -> Option<EarlyReturnGuardsResult> {
    if callee_method
        .access_flags
        .contains(MethodAccessFlags::SYNCHRONIZED)
        || !callee_exc_table.is_empty()
        || callee_code.is_empty()
    {
        return None;
    }
    let callee_is_static = callee_method
        .access_flags
        .contains(MethodAccessFlags::STATIC);
    if callee_is_static == has_recv {
        return None;
    }
    let desc = callee_cf
        .constant_pool
        .try_get_utf8(callee_method.descriptor_index)
        .ok()?;
    let (callee_params, callee_ret) = FieldType::parse_method_descriptor(desc).ok()?;
    if callee_ret.is_some() {
        return None;
    }

    // Map JVM parameter local slot -> `(typed_args_index, is_ref, is_int_like)`.
    let mut param_slots: Vec<(u16, usize, bool, bool)> = Vec::with_capacity(callee_params.len());
    let mut next_slot: u16 = u16::from(!callee_is_static);
    let arg_offset: usize = usize::from(!callee_is_static);
    for (param_idx, ft) in callee_params.iter().enumerate() {
        let is_ref = matches!(ft, FieldType::Object(_) | FieldType::Array(_));
        let is_int = matches!(
            ft,
            FieldType::Base(
                BaseType::Boolean
                    | BaseType::Byte
                    | BaseType::Char
                    | BaseType::Short
                    | BaseType::Int
            )
        );
        param_slots.push((next_slot, arg_offset + param_idx, is_ref, is_int));
        next_slot = next_slot.saturating_add(
            if matches!(ft, FieldType::Base(BaseType::Long | BaseType::Double)) {
                2
            } else {
                1
            },
        );
    }

    let n = callee_code.len();
    let mut pc_to_idx: AHashMap<usize, usize> = AHashMap::with_capacity(n);
    let mut idx_to_pc: Vec<usize> = Vec::with_capacity(n);
    for (idx, (bci, _)) in Instruction::with_offsets(callee_code).enumerate() {
        pc_to_idx.insert(bci, idx);
        idx_to_pc.push(bci);
    }

    let resolve_branch_target = |idx: usize| -> Option<usize> {
        let off = callee_code[idx].branch_offsets().next()?;
        let target_pc = usize::try_from(idx_to_pc[idx] as i64 + i64::from(off)).ok()?;
        let target_idx = *pc_to_idx.get(&target_pc)?;
        (target_idx > idx).then_some(target_idx)
    };

    let mut guards: Vec<EarlyReturnGuard> = Vec::new();
    let mut owners: Vec<Arc<dyn Any + Send + Sync>> = Vec::new();
    let mut steps = 0usize;

    search_early_return_guards(
        0,
        callee_cf,
        callee_class_ptr,
        callee_code,
        has_recv,
        &param_slots,
        inliner,
        &resolve_branch_target,
        &mut guards,
        &mut owners,
        &mut steps,
    )
    .then_some((guards, owners))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast::compiler::InlineCalleeCallback;
    use ristretto_classfile::ConstantPool;

    struct NoopInliner;

    impl InlineProvider for NoopInliner {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            _cp_index: u16,
            _f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
    }

    #[test]
    fn swap_after_merge_with_single_known_stack_element_does_not_keep_known_type_on_top() {
        let mut cp = ConstantPool::new();
        let cls = cp.add_class("SwapMerge").expect("class");
        let foo_ref = cp.add_method_ref(cls, "foo", "()V").expect("method ref");

        // 0: iload_1 (1)
        // 1: ifeq +5 -> 6 (3)    // target 6 clears abstract stack while an unknown ref is on stack
        // 4: aload_2 (1)
        // 5: pop (1)
        // 6: aload_0 (1)         // stack becomes [Some(Exact(99))]
        // 7: swap (1)            // swaps top with unknown element below -> top MUST be None!
        // 8: invokevirtual foo()V (3)
        // 11: pop (1)
        // 12: return (1)
        let instructions = vec![
            Instruction::Iload_1,
            Instruction::Ifeq(5),
            Instruction::Aload_2,
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Swap,
            Instruction::Invokevirtual(foo_ref),
            Instruction::Pop,
            Instruction::Return,
        ];
        let name_idx = cp.add_utf8("testSwap").expect("name");
        let desc_idx = cp
            .add_utf8("(LSwapMerge;ILjava/lang/Object;)V")
            .expect("desc");
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let mut known_params = AHashMap::default();
        known_params.insert(0usize, KnownParamType::Exact(99));

        let site_types = analyze_call_arg_types(
            &cp,
            &method,
            0x1000,
            0x2000,
            &instructions,
            &[],
            &NoopInliner,
            &known_params,
        );
        assert!(
            site_types.get(&8).and_then(|s| s.recv.as_ref()).is_none(),
            "swap with single known element above cleared merge stack must not leave known type as receiver"
        );
    }
}
