//! Counted-loop range-check elimination (RCE), field-backed loop bounds/arrays, pure inlined
//! callee verification, and loop-invariant non-volatile field hoisting analysis.

use super::super::ea::EaPlan;
use super::super::pipeline::BytecodeAnalysis;
use super::super::{InlineCalleeKind, InlinePlanEntry, InlineProvider, call_target_info};
use super::BytecodeCfg;
use crate::fast::abi::FastFieldKind;
use crate::instruction::{CallTarget, call_signature};
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{ConstantPool, FieldType, MethodAccessFlags};

/// Loop upper-bound expression recognized in a counted-loop header.
#[derive(Clone, Copy, Debug)]
pub(in crate::fast::compiler) enum LoopBound {
    /// Bound is a loop-invariant `int` local variable (`iload limit_local`).
    Local(usize),
    /// Bound is a compile-time `i32` constant.
    Const(i32),
    /// Bound is `arr.length` for a loop-invariant array local (`aload arr_local; arraylength`).
    ArrayLength(usize),
    /// Bound is a non-volatile `int` instance field of a loop-invariant local (`aload obj; getfield f`).
    InstanceField { obj_local: usize, byte_offset: i32 },
    /// Bound is a 2-hop non-volatile `int` instance field (`aload obj; getfield outer; getfield inner`),
    /// common in non-static Java inner classes reading an enclosing class field (`this$0.dimension`).
    NestedInstanceField {
        obj_local: usize,
        outer_offset: i32,
        inner_offset: i32,
    },
}

/// Source of a loop-invariant array reference.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(in crate::fast::compiler) enum ArraySource {
    /// Loop-invariant Java local slot (`aload slot`).
    Local(usize),
    /// Non-volatile reference instance field of a loop-invariant Java local (`aload obj; getfield f`).
    Field { obj_local: usize, byte_offset: i32 },
}

/// Non-volatile loop-invariant instance field hoisted into the pre-loop guard.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::fast::compiler) struct HoistedLoopField {
    pub(in crate::fast::compiler) obj_local: usize,
    pub(in crate::fast::compiler) byte_offset: i32,
    pub(in crate::fast::compiler) kind: FastFieldKind,
}

/// Loop induction-variable step expression recognized in a counted loop.
#[derive(Clone, Copy, Debug)]
pub(in crate::fast::compiler) enum LoopStep {
    /// Constant positive `iinc iv, step` (`step >= 1`).
    Const(i32),
    /// Loop-invariant `int` local variable (`iload iv; iload step_local; iadd; istore iv`).
    Local(usize),
    /// Positive constant multiple of a loop-invariant `int` local (`iv += scale * step_local`,
    /// e.g. `b += 2 * dual` in FFT butterflies).
    ScaledLocal { scale: i32, local: usize },
}

/// Guarded array range requirement `iv_scale * iv + sum(inv_terms) + [min_off..=max_off]` for a
/// loop-invariant array local or hoisted reference field.
#[derive(Clone, Copy, Debug)]
pub(in crate::fast::compiler) struct GuardedArrayRange {
    pub(in crate::fast::compiler) arr_source: ArraySource,
    pub(in crate::fast::compiler) iv_scale: i32,
    pub(in crate::fast::compiler) inv_terms: [(usize, i32); 2],
    pub(in crate::fast::compiler) inv_count: u8,
    pub(in crate::fast::compiler) min_off: i32,
    pub(in crate::fast::compiler) max_off: i32,
}

/// Pure, versionable inner counted loop whose pre-loop guard enables eliminating all checked array
/// bounds & null checks inside the cloned fast loop body.
#[derive(Debug)]
pub(in crate::fast::compiler) struct VersionedCountedLoop {
    /// Bytecode offset of the loop header (`header_pc`).
    pub(in crate::fast::compiler) header_pc: usize,
    /// Instruction index immediately following the header block (body start for 2-block loops).
    pub(in crate::fast::compiler) header_end_ins_idx: usize,
    /// Inclusive instruction slice `(start_idx, end_idx)` covering all blocks in the loop.
    pub(in crate::fast::compiler) start_ins_idx: usize,
    pub(in crate::fast::compiler) end_ins_idx: usize,
    /// Bytecode offsets of all blocks belonging to this loop.
    pub(in crate::fast::compiler) loop_block_pcs: AHashSet<usize>,
    /// Induction variable Java local slot.
    pub(in crate::fast::compiler) iv_local: usize,
    /// Loop upper bound expression.
    pub(in crate::fast::compiler) bound: LoopBound,
    /// `true` for `iv < bound` (`if_icmpge exit`); `false` for `iv <= bound` (`if_icmpgt exit`).
    pub(in crate::fast::compiler) strict_lt: bool,
    /// Positive induction-variable step.
    pub(in crate::fast::compiler) step: LoopStep,
    /// All Java local slots written anywhere inside the loop.
    pub(in crate::fast::compiler) modified_locals: AHashSet<usize>,
    /// Pre-loop guard array checks required to enter the unchecked fast version.
    pub(in crate::fast::compiler) guarded_arrays: Vec<GuardedArrayRange>,
    /// Loop-invariant arrays accessed with non-IV indices (e.g. `x[col[i]]`) whose null check
    /// and length load can be hoisted into the pre-loop guard.
    pub(in crate::fast::compiler) invariant_arrays: Vec<ArraySource>,
    /// Additional non-volatile loop-invariant instance fields hoisted once before the fast loop.
    pub(in crate::fast::compiler) hoisted_fields: Vec<HoistedLoopField>,
    /// `true` when the loop body contains unconditionally-inlined pure callees.
    pub(in crate::fast::compiler) has_inlined_calls: bool,
    /// Exact bytecode offsets (`*aload` / primitive `*astore`) whose null + bounds checks can be
    /// skipped inside the fast loop version.
    pub(in crate::fast::compiler) elided_bcis: AHashSet<usize>,
}

/// Detects pure inner counted loops eligible for pre-loop range-check versioning.
#[expect(
    clippy::too_many_arguments,
    reason = "loop versioning checks CFG, inline plans, field resolution, and scope analyses"
)]
#[expect(
    clippy::too_many_lines,
    reason = "loop discovery combines dominance, purity/callee checks, bound/step parsing, and RCE"
)]
pub(in crate::fast::compiler) fn detect_versioned_counted_loops(
    cfg: &BytecodeCfg,
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    block_stack_params: &AHashMap<usize, Vec<(cranelift::prelude::Type, bool)>>,
    constant_pool: &ConstantPool<'_>,
    inliner: &dyn InlineProvider,
    declaring_class_ptr: usize,
    method_kind_flags: i32,
    in_init_method: bool,
    scope_id: usize,
    inline_plan: &AHashMap<(usize, usize), InlinePlanEntry>,
    scope_analyses: &AHashMap<usize, BytecodeAnalysis>,
    ea_plan: &EaPlan,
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
        // Require header to be the lowest block index; non-loop early-exit blocks inside
        // `min_bi..=max_bi` are permitted and routed back to `outside_blocks` during fast emission.
        if !valid_structure || min_bi != header_bi {
            continue;
        }

        let start_ins_idx = cfg.block_ranges[min_bi].0;
        let end_ins_idx = cfg.block_ranges[max_bi].1;
        if start_ins_idx >= end_ins_idx || end_ins_idx > instructions.len() {
            continue;
        }

        // Reject loops whose in-loop blocks overlap any exception handler range.
        let mut sorted_loop_bis: Vec<usize> = loop_bis.iter().copied().collect();
        sorted_loop_bis.sort_unstable();
        let covered_by_handler = sorted_loop_bis.iter().any(|&bi| {
            let (bs, be) = cfg.block_ranges[bi];
            if bs >= be {
                return false;
            }
            let b_start_pc = pc_of_ins[bs];
            let b_end_pc = pc_of_ins[be - 1];
            exception_table.iter().any(|e| {
                let rs = usize::from(e.range_pc.start);
                let re = usize::from(e.range_pc.end);
                rs <= b_end_pc && re > b_start_pc
            })
        });
        if covered_by_handler {
            continue;
        }

        // Verify all instructions in `loop_bis` consume ZERO inline-cache slots, have no
        // non-inlined calls/allocs/monitors, and record all written field offsets & volatile ops.
        let mut pure_loop = true;
        let mut has_inlined_calls = false;
        let mut inlined_insns = 0usize;
        let mut has_volatile_access = false;
        let mut written_field_offsets: AHashSet<i32> = AHashSet::default();
        for &bi in &sorted_loop_bis {
            let (bs, be) = cfg.block_ranges[bi];
            for ins_idx in bs..be {
                let ins = &instructions[ins_idx];
                let bci = pc_of_ins[ins_idx];
                if !check_loop_instruction(
                    ins,
                    bci,
                    constant_pool,
                    inliner,
                    declaring_class_ptr,
                    method_kind_flags,
                    scope_id,
                    inline_plan,
                    scope_analyses,
                    0,
                    &mut has_inlined_calls,
                    &mut inlined_insns,
                    &mut has_volatile_access,
                    &mut written_field_offsets,
                ) {
                    pure_loop = false;
                    break;
                }
            }
            if !pure_loop {
                break;
            }
        }
        if !pure_loop {
            continue;
        }

        // Parse canonical counted-loop header condition.
        let (h_start, h_end) = cfg.block_ranges[header_bi];
        let header_ins = &instructions[h_start..h_end];
        let Some((iv_local, bound, strict_lt, exit_pc)) = parse_header_condition(
            header_ins,
            &pc_of_ins[h_start..h_end],
            inliner,
            declaring_class_ptr,
            in_init_method,
            scope_id,
            ea_plan,
        ) else {
            continue;
        };
        if cfg
            .leader_index
            .get(&exit_pc)
            .is_some_and(|bi| loop_bis.contains(bi))
        {
            continue;
        }

        // Collect all locals modified anywhere in `loop_bis` and find the unique IV update.
        let Some((modified_locals, step, iv_update_ins_idx)) =
            analyze_loop_modifications(cfg, &sorted_loop_bis, instructions, iv_local)
        else {
            continue;
        };

        // Bound and step locals/fields must be loop-invariant!
        match bound {
            LoopBound::Local(l) | LoopBound::ArrayLength(l) if modified_locals.contains(&l) => {
                continue;
            }
            LoopBound::InstanceField {
                obj_local,
                byte_offset,
            } if has_volatile_access
                || modified_locals.contains(&obj_local)
                || written_field_offsets.contains(&byte_offset) =>
            {
                continue;
            }
            LoopBound::NestedInstanceField {
                obj_local,
                outer_offset,
                inner_offset,
            } if has_volatile_access
                || modified_locals.contains(&obj_local)
                || written_field_offsets.contains(&outer_offset)
                || written_field_offsets.contains(&inner_offset) =>
            {
                continue;
            }
            _ => {}
        }
        match step {
            LoopStep::Local(step_local)
            | LoopStep::ScaledLocal {
                local: step_local, ..
            } if modified_locals.contains(&step_local) || step_local == iv_local => {
                continue;
            }
            _ => {}
        }

        // Symbolically simulate stack over loop blocks to find all RCE-eligible array accesses
        // and loop-invariant non-volatile field loads.
        let (guarded_arrays, invariant_arrays, hoisted_fields, elided_bcis) = find_rce_accesses(
            cfg,
            instructions,
            &pc_of_ins,
            constant_pool,
            inliner,
            declaring_class_ptr,
            header_bi,
            &loop_bis,
            iv_local,
            iv_update_ins_idx,
            &modified_locals,
            has_volatile_access,
            &written_field_offsets,
            bound,
            scope_id,
            ea_plan,
        );
        if elided_bcis.is_empty() || guarded_arrays.is_empty() || guarded_arrays.len() > 8 {
            continue;
        }

        let loop_block_pcs: AHashSet<usize> = loop_bis.iter().map(|&bi| cfg.leaders[bi]).collect();
        claimed_blocks.extend(loop_bis);
        result.push(VersionedCountedLoop {
            header_pc,
            header_end_ins_idx: h_end,
            start_ins_idx,
            end_ins_idx,
            loop_block_pcs,
            iv_local,
            bound,
            strict_lt,
            step,
            modified_locals,
            guarded_arrays,
            invariant_arrays,
            hoisted_fields,
            has_inlined_calls,
            elided_bcis,
        });
    }

    result
}

const fn call_target_for_ins(ins: &Instruction) -> Option<CallTarget> {
    match ins {
        Instruction::Invokevirtual(idx) => Some(CallTarget::Virtual(*idx)),
        Instruction::Invokespecial(idx) => Some(CallTarget::Special(*idx)),
        Instruction::Invokestatic(idx) => Some(CallTarget::Static(*idx)),
        Instruction::Invokeinterface(idx, count) => Some(CallTarget::Interface(*idx, *count)),
        _ => None,
    }
}

/// Maximum total reachable bytecode instructions across all unconditionally-inlined callees
/// inside a versioned counted loop (prevents duplicating large multi-branch callees just to elide
/// a single array bounds check).
const MAX_VERSIONED_INLINED_INSNS: usize = 24;

#[expect(
    clippy::too_many_arguments,
    reason = "recursive purity check validates IC-freeness and field writes across inlined callees"
)]
fn check_loop_instruction(
    ins: &Instruction,
    bci: usize,
    constant_pool: &ConstantPool<'_>,
    inliner: &dyn InlineProvider,
    declaring_class_ptr: usize,
    method_kind_flags: i32,
    scope_id: usize,
    inline_plan: &AHashMap<(usize, usize), InlinePlanEntry>,
    scope_analyses: &AHashMap<usize, BytecodeAnalysis>,
    inline_depth: usize,
    has_inlined_calls: &mut bool,
    inlined_insns: &mut usize,
    has_volatile_access: &mut bool,
    written_field_offsets: &mut AHashSet<i32>,
) -> bool {
    match ins {
        Instruction::New(_)
        | Instruction::Newarray(_)
        | Instruction::Anewarray(_)
        | Instruction::Multianewarray(_, _)
        | Instruction::Aastore
        | Instruction::Invokedynamic(_)
        | Instruction::Monitorenter
        | Instruction::Monitorexit
        | Instruction::Athrow
        | Instruction::Putstatic(_) => false,
        Instruction::Checkcast(idx) | Instruction::Instanceof(idx) => inliner
            .resolve_type_check_target(declaring_class_ptr, *idx)
            .is_some_and(|r| r.is_any_object || r.is_exact_iff),
        Instruction::Invokevirtual(_)
        | Instruction::Invokespecial(_)
        | Instruction::Invokestatic(_)
        | Instruction::Invokeinterface(_, _) => {
            if inline_depth >= 6 {
                return false;
            }
            let Some(InlinePlanEntry::Unconditional {
                child_scope_id,
                kind: InlineCalleeKind::Direct,
                exact_tid,
                ..
            }) = inline_plan.get(&(scope_id, bci))
            else {
                return false;
            };
            let Some(target) = call_target_for_ins(ins) else {
                return false;
            };
            let (cp_idx, _, kind_code) = call_target_info(target);
            *has_inlined_calls = true;
            let mut callee_ok = false;
            let mut verify_callee = |cf: &ristretto_classfile::ClassFile<'_>,
                                     m: &ristretto_classfile::Method,
                                     cptr: usize| {
                if m.access_flags.contains(MethodAccessFlags::SYNCHRONIZED) {
                    return;
                }
                let Some((code, exc_table)) = m.attributes.iter().find_map(|a| {
                    if let Attribute::Code {
                        code,
                        exception_table,
                        ..
                    } = a
                    {
                        Some((code.as_slice(), exception_table.as_slice()))
                    } else {
                        None
                    }
                }) else {
                    return;
                };
                if !exc_table.is_empty() {
                    return;
                }
                let analysis = scope_analyses.get(child_scope_id);
                let child_flags: i32 = match cf
                    .constant_pool
                    .try_get_utf8(m.name_index)
                    .map(|s| s.to_str_lossy())
                    .as_deref()
                {
                    Ok("<init>") => 1 << 30,
                    Ok("<clinit>") => 1 << 29,
                    _ => 0,
                };
                for (ci, (cbci, cins)) in Instruction::with_offsets(code).enumerate() {
                    if analysis.is_some_and(|a| !a.reachable[ci]) {
                        continue;
                    }
                    *inlined_insns += 1;
                    if *inlined_insns > MAX_VERSIONED_INLINED_INSNS {
                        return;
                    }
                    if cins.branch_offsets().any(|off| off <= 0) {
                        return;
                    }
                    if !check_loop_instruction(
                        cins,
                        cbci,
                        &cf.constant_pool,
                        inliner,
                        cptr,
                        child_flags,
                        *child_scope_id,
                        inline_plan,
                        scope_analyses,
                        inline_depth + 1,
                        has_inlined_calls,
                        inlined_insns,
                        has_volatile_access,
                        written_field_offsets,
                    ) {
                        return;
                    }
                }
                callee_ok = true;
            };
            if let Some(tid) = exact_tid {
                let mut seen = false;
                let _ = inliner.with_tids_callees(
                    declaring_class_ptr,
                    kind_code,
                    cp_idx,
                    &[*tid],
                    &mut |_, cf, m, cptr, _, _| {
                        if !seen {
                            seen = true;
                            verify_callee(cf, m, cptr);
                        }
                    },
                );
            } else {
                let _ = inliner.with_inline_callee(
                    declaring_class_ptr,
                    kind_code,
                    cp_idx,
                    &mut |cf, m, cptr, _, _, _| {
                        verify_callee(cf, m, cptr);
                    },
                );
            }
            callee_ok
        }
        Instruction::Ldc(idx) => matches!(
            constant_pool.get(u16::from(*idx)),
            Some(
                ristretto_classfile::Constant::Integer(_)
                    | ristretto_classfile::Constant::Float(_)
                    | ristretto_classfile::Constant::Long(_)
                    | ristretto_classfile::Constant::Double(_)
            )
        ),
        Instruction::Ldc_w(idx) => matches!(
            constant_pool.get(*idx),
            Some(
                ristretto_classfile::Constant::Integer(_)
                    | ristretto_classfile::Constant::Float(_)
                    | ristretto_classfile::Constant::Long(_)
                    | ristretto_classfile::Constant::Double(_)
            )
        ),
        Instruction::Getfield(idx) => {
            if let Some(r) = inliner.resolve_instance_field(declaring_class_ptr, *idx) {
                if r.is_volatile {
                    *has_volatile_access = true;
                }
                true
            } else {
                false
            }
        }
        Instruction::Putfield(idx) => {
            if let Some(r) = inliner.resolve_instance_field(declaring_class_ptr, *idx)
                && (!r.is_final
                    || (method_kind_flags == (1 << 30)
                        && declaring_class_ptr == r.declaring_class_ptr))
            {
                if r.is_volatile {
                    *has_volatile_access = true;
                }
                written_field_offsets.insert(r.byte_offset as i32);
                true
            } else {
                false
            }
        }
        Instruction::Getstatic(idx) => {
            if let Some(r) = inliner.resolve_static_field(declaring_class_ptr, *idx) {
                if r.is_volatile {
                    *has_volatile_access = true;
                }
                true
            } else {
                false
            }
        }
        _ => true,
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
    inliner: &dyn InlineProvider,
    declaring_class_ptr: usize,
    in_init_method: bool,
    scope_id: usize,
    ea_plan: &EaPlan,
) -> Option<(usize, LoopBound, bool, usize)> {
    let (strict_lt, rel_off, branch_pc) = match (header_ins.last()?, *header_pcs.last()?) {
        (Instruction::If_icmpge(off), pc) => (true, *off, pc),
        (Instruction::If_icmpgt(off), pc) => (false, *off, pc),
        _ => return None,
    };
    let exit_pc = usize::try_from(i64::try_from(branch_pc).ok()? + i64::from(rel_off)).ok()?;

    // Case 1: `[iload iv, iload limit | const, if_icmpge/gt]`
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
    // Case 3: `[iload iv, aload obj, getfield f, if_icmpge/gt]`
    if let [first, second, Instruction::Getfield(cp_idx), _] = header_ins
        && let Some(&field_pc) = header_pcs.get(2)
        && !ea_plan
            .scalar_field_access
            .contains_key(&(scope_id, field_pc))
        && let Some(iv) = iload_index(first)
        && let Some(obj_local) = aload_index(second)
        && let Some(resolved) = inliner.resolve_instance_field(declaring_class_ptr, *cp_idx)
        && !resolved.is_volatile
        && resolved.field_kind == FastFieldKind::Int
    {
        return Some((
            iv,
            LoopBound::InstanceField {
                obj_local,
                byte_offset: resolved.byte_offset as i32,
            },
            strict_lt,
            exit_pc,
        ));
    }
    // Case 4: `[iload iv, aload obj, getfield outer_f, getfield inner_f, if_icmpge/gt]`
    // `outer_f` is hoisted into `fast_dom_facts.immutable_fields` (not stored in a ShadowFrame
    // local across backedge GC safepoints), so require a strictly immutable trusted-final field
    // outside `<init>` (e.g. `this$0`, record components, hidden-class fields) so the rooted
    // `obj_local` keeps `outer` strongly reachable for the entire loop.
    if !in_init_method
        && let [
            first,
            second,
            Instruction::Getfield(outer_cp_idx),
            Instruction::Getfield(inner_cp_idx),
            _,
        ] = header_ins
        && let Some(&outer_pc) = header_pcs.get(2)
        && let Some(&inner_pc) = header_pcs.get(3)
        && !ea_plan
            .scalar_field_access
            .contains_key(&(scope_id, outer_pc))
        && !ea_plan
            .scalar_field_access
            .contains_key(&(scope_id, inner_pc))
        && let Some(iv) = iload_index(first)
        && let Some(obj_local) = aload_index(second)
        && let Some(outer_resolved) =
            inliner.resolve_instance_field(declaring_class_ptr, *outer_cp_idx)
        && !outer_resolved.is_volatile
        && outer_resolved.is_final
        && outer_resolved.trust_final
        && outer_resolved.field_kind == FastFieldKind::Reference
        && let Some(inner_resolved) =
            inliner.resolve_instance_field(declaring_class_ptr, *inner_cp_idx)
        && !inner_resolved.is_volatile
        && inner_resolved.field_kind == FastFieldKind::Int
    {
        return Some((
            iv,
            LoopBound::NestedInstanceField {
                obj_local,
                outer_offset: outer_resolved.byte_offset as i32,
                inner_offset: inner_resolved.byte_offset as i32,
            },
            strict_lt,
            exit_pc,
        ));
    }
    None
}

fn parse_iv_store_step(block_ins: &[Instruction], rel: usize, iv_local: usize) -> Option<LoopStep> {
    if rel < 3 {
        return None;
    }
    let [a, b, Instruction::Iadd] = &block_ins[rel - 3..rel] else {
        return None;
    };
    let operand_step = |ins: &Instruction| -> Option<LoopStep> {
        iload_index(ins)
            .map(LoopStep::Local)
            .or_else(|| int_const_value(ins).filter(|&c| c > 0).map(LoopStep::Const))
    };
    if iload_index(a) == Some(iv_local)
        && let Some(step) = operand_step(b)
    {
        return Some(step);
    }
    if iload_index(b) == Some(iv_local)
        && let Some(step) = operand_step(a)
    {
        return Some(step);
    }
    if rel >= 5 {
        return parse_scaled_step_add(&block_ins[rel - 5..rel], iv_local);
    }
    None
}

fn analyze_loop_modifications(
    cfg: &BytecodeCfg,
    sorted_loop_bis: &[usize],
    instructions: &[Instruction],
    iv_local: usize,
) -> Option<(AHashSet<usize>, LoopStep, usize)> {
    let mut modified = AHashSet::default();
    let mut iv_step: Option<(LoopStep, usize)> = None;

    for &bi in sorted_loop_bis {
        let (bs, be) = cfg.block_ranges[bi];
        let block_ins = &instructions[bs..be];
        for (rel, ins) in block_ins.iter().enumerate() {
            let abs = bs + rel;
            for local in written_local(ins).into_iter().flatten() {
                modified.insert(local);
                if local != iv_local {
                    continue;
                }
                if iv_step.is_some() {
                    return None;
                }
                let step = match ins {
                    Instruction::Iinc(i, d) if usize::from(*i) == iv_local && *d > 0 => {
                        LoopStep::Const(i32::from(*d))
                    }
                    Instruction::Iinc_w(i, d) if usize::from(*i) == iv_local && *d > 0 => {
                        LoopStep::Const(i32::from(*d))
                    }
                    _ if istore_index(ins) == Some(iv_local) => {
                        parse_iv_store_step(block_ins, rel, iv_local)?
                    }
                    _ => return None,
                };
                iv_step = Some((step, abs));
            }
        }
    }

    let (step, update_idx) = iv_step?;
    Some((modified, step, update_idx))
}

fn parse_scaled_local_mul(
    a: &Instruction,
    b: &Instruction,
    op: &Instruction,
) -> Option<(i32, usize)> {
    match op {
        Instruction::Imul => {
            if let (Some(c), Some(l)) = (int_const_value(a), iload_index(b)) {
                (2..=16).contains(&c).then_some((c, l))
            } else if let (Some(l), Some(c)) = (iload_index(a), int_const_value(b)) {
                (2..=16).contains(&c).then_some((c, l))
            } else {
                None
            }
        }
        Instruction::Ishl => {
            let (Some(l), Some(s)) = (iload_index(a), int_const_value(b)) else {
                return None;
            };
            (1..=4).contains(&s).then_some((1i32 << s, l))
        }
        _ => None,
    }
}

fn parse_scaled_step_add(prev5: &[Instruction], iv_local: usize) -> Option<LoopStep> {
    if !matches!(prev5[4], Instruction::Iadd) {
        return None;
    }
    if iload_index(&prev5[0]) == Some(iv_local)
        && let Some((scale, local)) = parse_scaled_local_mul(&prev5[1], &prev5[2], &prev5[3])
    {
        return Some(LoopStep::ScaledLocal { scale, local });
    }
    if iload_index(&prev5[3]) == Some(iv_local)
        && let Some((scale, local)) = parse_scaled_local_mul(&prev5[0], &prev5[1], &prev5[2])
    {
        return Some(LoopStep::ScaledLocal { scale, local });
    }
    None
}

/// Linear affine integer expression `iv_scale * iv + sum(inv_terms) + off` with bounded
/// coefficients so pre-loop 64-bit guards can prove zero 32-bit intermediate wrap.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
struct AffineExpr {
    iv_scale: i32,
    inv_terms: [(usize, i32); 2],
    inv_count: u8,
    off: i32,
}

impl AffineExpr {
    const fn constant(off: i32) -> Option<Self> {
        if off >= -16 && off <= 16 {
            Some(Self {
                iv_scale: 0,
                inv_terms: [(usize::MAX, 0); 2],
                inv_count: 0,
                off,
            })
        } else {
            None
        }
    }

    const fn iv() -> Self {
        Self {
            iv_scale: 1,
            inv_terms: [(usize::MAX, 0); 2],
            inv_count: 0,
            off: 0,
        }
    }

    const fn inv_local(local: usize) -> Self {
        Self {
            iv_scale: 0,
            inv_terms: [(local, 1), (usize::MAX, 0)],
            inv_count: 1,
            off: 0,
        }
    }

    fn add_scaled(self, other: Self, sign: i32) -> Option<Self> {
        let iv_scale = self
            .iv_scale
            .checked_add(other.iv_scale.checked_mul(sign)?)?;
        if !(0..=8).contains(&iv_scale) {
            return None;
        }
        let off = self.off.checked_add(other.off.checked_mul(sign)?)?;
        if !(-16..=16).contains(&off) {
            return None;
        }
        let mut terms: [(usize, i32); 2] = self.inv_terms;
        let mut count = usize::from(self.inv_count);
        for &(loc, coeff) in &other.inv_terms[..usize::from(other.inv_count)] {
            let delta = coeff.checked_mul(sign)?;
            if let Some(pos) = terms[..count].iter().position(|&(l, _)| l == loc) {
                let nc = terms[pos].1.checked_add(delta)?;
                if !(-8..=8).contains(&nc) {
                    return None;
                }
                if nc == 0 {
                    if pos + 1 < count {
                        terms[pos] = terms[pos + 1];
                    }
                    count -= 1;
                    terms[count] = (usize::MAX, 0);
                } else {
                    terms[pos].1 = nc;
                }
            } else {
                if count >= 2 || !(-8..=8).contains(&delta) {
                    return None;
                }
                terms[count] = (loc, delta);
                count += 1;
            }
        }
        if count == 2 && terms[0].0 > terms[1].0 {
            terms.swap(0, 1);
        }
        Some(Self {
            iv_scale,
            inv_terms: terms,
            inv_count: count as u8,
            off,
        })
    }

    fn scale_by(self, factor: i32) -> Option<Self> {
        if !(1..=8).contains(&factor) {
            return None;
        }
        let iv_scale = self.iv_scale.checked_mul(factor)?;
        if !(0..=8).contains(&iv_scale) {
            return None;
        }
        let off = self.off.checked_mul(factor)?;
        if !(-16..=16).contains(&off) {
            return None;
        }
        let mut terms = self.inv_terms;
        for slot in &mut terms[..usize::from(self.inv_count)] {
            let nc = slot.1.checked_mul(factor)?;
            if !(-8..=8).contains(&nc) {
                return None;
            }
            slot.1 = nc;
        }
        Some(Self {
            iv_scale,
            inv_terms: terms,
            inv_count: self.inv_count,
            off,
        })
    }

    const fn as_const_i32(self) -> Option<i32> {
        if self.iv_scale == 0 && self.inv_count == 0 {
            Some(self.off)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SymVal {
    Unknown,
    LocalRef(usize),
    FieldRef { obj_local: usize, byte_offset: i32 },
    Affine(AffineExpr),
}

impl SymVal {
    const fn as_array_source(self) -> Option<ArraySource> {
        match self {
            Self::LocalRef(l) => Some(ArraySource::Local(l)),
            Self::FieldRef {
                obj_local,
                byte_offset,
            } => Some(ArraySource::Field {
                obj_local,
                byte_offset,
            }),
            Self::Unknown | Self::Affine(_) => None,
        }
    }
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

type BlockSymState = (Vec<SymSlot>, AHashMap<usize, SymVal>, bool);
type AffineRangeKey = (ArraySource, i32, [(usize, i32); 2], u8);

#[expect(
    clippy::too_many_arguments,
    reason = "symbolic RCE pass tracks CFG, field resolution, written offsets, and loop invariants"
)]
#[expect(
    clippy::too_many_lines,
    reason = "abstract stack interpreter covers JVM stack manipulation, affine math, and field/array ops"
)]
fn find_rce_accesses(
    cfg: &BytecodeCfg,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    constant_pool: &ConstantPool<'_>,
    inliner: &dyn InlineProvider,
    declaring_class_ptr: usize,
    header_bi: usize,
    loop_bis: &AHashSet<usize>,
    iv_local: usize,
    iv_update_ins_idx: usize,
    modified_locals: &AHashSet<usize>,
    has_volatile_access: bool,
    written_field_offsets: &AHashSet<i32>,
    bound: LoopBound,
    scope_id: usize,
    ea_plan: &EaPlan,
) -> (
    Vec<GuardedArrayRange>,
    Vec<ArraySource>,
    Vec<HoistedLoopField>,
    AHashSet<usize>,
) {
    let mut entry_states: AHashMap<usize, BlockSymState> = AHashMap::default();
    entry_states.insert(header_bi, (Vec::new(), AHashMap::default(), false));
    let mut worklist = vec![header_bi];

    let mut array_ranges: AHashMap<AffineRangeKey, (i32, i32)> = AHashMap::default();
    let mut guarded_arr_sources: AHashSet<ArraySource> = AHashSet::default();
    let mut invariant_arr_set: AHashSet<ArraySource> = AHashSet::default();
    let mut hoisted_field_map: AHashMap<(usize, i32), FastFieldKind> = AHashMap::default();
    let mut elided_bcis: AHashSet<usize> = AHashSet::default();
    let mut disqualified_bcis: AHashSet<usize> = AHashSet::default();

    while let Some(bi) = worklist.pop() {
        let Some((mut stack, mut local_syms, mut iv_modified)) = entry_states.get(&bi).cloned()
        else {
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
                    let val = if idx == iv_local {
                        if iv_modified {
                            SymVal::Unknown
                        } else {
                            SymVal::Affine(AffineExpr::iv())
                        }
                    } else if !modified_locals.contains(&idx) {
                        SymVal::Affine(AffineExpr::inv_local(idx))
                    } else {
                        local_syms.get(&idx).copied().unwrap_or(SymVal::Unknown)
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                ins if istore_index(ins).is_some() => {
                    let idx = istore_index(ins).unwrap_or(0);
                    let val = stack.pop().unwrap_or(SYM_CAT1).val;
                    if idx != iv_local {
                        if matches!(val, SymVal::Affine(_)) {
                            local_syms.insert(idx, val);
                        } else {
                            local_syms.remove(&idx);
                        }
                    }
                }
                Instruction::Iinc(i, d) => {
                    let idx = usize::from(*i);
                    if idx != iv_local {
                        if let Some(SymVal::Affine(e)) = local_syms.get(&idx).copied()
                            && let Some(delta) = AffineExpr::constant(i32::from(*d))
                            && let Some(updated) = e.add_scaled(delta, 1)
                        {
                            local_syms.insert(idx, SymVal::Affine(updated));
                        } else {
                            local_syms.remove(&idx);
                        }
                    }
                }
                Instruction::Iinc_w(i, d) => {
                    let idx = usize::from(*i);
                    if idx != iv_local {
                        if let Some(SymVal::Affine(e)) = local_syms.get(&idx).copied()
                            && let Some(delta) = AffineExpr::constant(i32::from(*d))
                            && let Some(updated) = e.add_scaled(delta, 1)
                        {
                            local_syms.insert(idx, SymVal::Affine(updated));
                        } else {
                            local_syms.remove(&idx);
                        }
                    }
                }
                ins if int_const_value(ins).is_some() => {
                    let c = int_const_value(ins).unwrap_or(0);
                    let val = AffineExpr::constant(c).map_or(SymVal::Unknown, SymVal::Affine);
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Iadd => {
                    let b = stack.pop().unwrap_or(SYM_CAT1).val;
                    let a = stack.pop().unwrap_or(SYM_CAT1).val;
                    let val = match (a, b) {
                        (SymVal::Affine(ea), SymVal::Affine(eb)) => {
                            ea.add_scaled(eb, 1).map_or(SymVal::Unknown, SymVal::Affine)
                        }
                        _ => SymVal::Unknown,
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Isub => {
                    let b = stack.pop().unwrap_or(SYM_CAT1).val;
                    let a = stack.pop().unwrap_or(SYM_CAT1).val;
                    let val = match (a, b) {
                        (SymVal::Affine(ea), SymVal::Affine(eb)) => ea
                            .add_scaled(eb, -1)
                            .map_or(SymVal::Unknown, SymVal::Affine),
                        _ => SymVal::Unknown,
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Imul => {
                    let b = stack.pop().unwrap_or(SYM_CAT1).val;
                    let a = stack.pop().unwrap_or(SYM_CAT1).val;
                    let val = match (a, b) {
                        (SymVal::Affine(ea), SymVal::Affine(eb)) => {
                            if let Some(k) = eb.as_const_i32() {
                                ea.scale_by(k).map_or(SymVal::Unknown, SymVal::Affine)
                            } else if let Some(k) = ea.as_const_i32() {
                                eb.scale_by(k).map_or(SymVal::Unknown, SymVal::Affine)
                            } else {
                                SymVal::Unknown
                            }
                        }
                        _ => SymVal::Unknown,
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Ishl => {
                    let b = stack.pop().unwrap_or(SYM_CAT1).val;
                    let a = stack.pop().unwrap_or(SYM_CAT1).val;
                    let val = match (a, b) {
                        (SymVal::Affine(ea), SymVal::Affine(eb))
                            if let Some(s) = eb.as_const_i32()
                                && (0..=3).contains(&s) =>
                        {
                            ea.scale_by(1i32 << s)
                                .map_or(SymVal::Unknown, SymVal::Affine)
                        }
                        _ => SymVal::Unknown,
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Dup => {
                    let top = stack.last().copied().unwrap_or(SYM_CAT1);
                    stack.push(top);
                }
                Instruction::Dup2 => {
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
                    if let (Some(arr_source), SymVal::Affine(expr)) =
                        (arr_sym.as_array_source(), idx_sym)
                        && expr.iv_scale >= 1
                    {
                        elided_bcis.insert(bci);
                        guarded_arr_sources.insert(arr_source);
                        array_ranges
                            .entry((arr_source, expr.iv_scale, expr.inv_terms, expr.inv_count))
                            .and_modify(|(mn, mx)| {
                                *mn = (*mn).min(expr.off);
                                *mx = (*mx).max(expr.off);
                            })
                            .or_insert((expr.off, expr.off));
                    } else {
                        if let Some(arr_source) = arr_sym.as_array_source() {
                            invariant_arr_set.insert(arr_source);
                        }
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
                    if let (Some(arr_source), SymVal::Affine(expr)) =
                        (arr_sym.as_array_source(), idx_sym)
                        && expr.iv_scale >= 1
                    {
                        elided_bcis.insert(bci);
                        guarded_arr_sources.insert(arr_source);
                        array_ranges
                            .entry((arr_source, expr.iv_scale, expr.inv_terms, expr.inv_count))
                            .and_modify(|(mn, mx)| {
                                *mn = (*mn).min(expr.off);
                                *mx = (*mx).max(expr.off);
                            })
                            .or_insert((expr.off, expr.off));
                    } else {
                        if let Some(arr_source) = arr_sym.as_array_source() {
                            invariant_arr_set.insert(arr_source);
                        }
                        disqualified_bcis.insert(bci);
                    }
                }
                Instruction::Getfield(idx) => {
                    let obj_sym = stack.pop().unwrap_or(SYM_CAT1).val;
                    let cat2 = field_is_cat2(constant_pool, *idx);
                    let mut pushed_val = SymVal::Unknown;
                    if !has_volatile_access
                        && !ea_plan.scalar_field_access.contains_key(&(scope_id, bci))
                        && let SymVal::LocalRef(obj_local) = obj_sym
                        && let Some(resolved) =
                            inliner.resolve_instance_field(declaring_class_ptr, *idx)
                        && !resolved.is_volatile
                        && !written_field_offsets.contains(&(resolved.byte_offset as i32))
                    {
                        let byte_offset = resolved.byte_offset as i32;
                        hoisted_field_map.insert((obj_local, byte_offset), resolved.field_kind);
                        if resolved.field_kind == FastFieldKind::Reference {
                            pushed_val = SymVal::FieldRef {
                                obj_local,
                                byte_offset,
                            };
                        }
                    }
                    stack.push(SymSlot {
                        val: pushed_val,
                        cat2,
                    });
                }
                Instruction::Getstatic(idx) => {
                    let cat2 = field_is_cat2(constant_pool, *idx);
                    stack.push(if cat2 { SYM_CAT2 } else { SYM_CAT1 });
                }
                Instruction::Invokevirtual(_)
                | Instruction::Invokespecial(_)
                | Instruction::Invokestatic(_)
                | Instruction::Invokeinterface(_, _) => {
                    if let Some(target) = call_target_for_ins(ins)
                        && let Ok((params, ret)) = call_signature(constant_pool, target)
                    {
                        let has_recv = !matches!(target, CallTarget::Static(_));
                        let pop_count = params.len() + usize::from(has_recv);
                        for _ in 0..pop_count {
                            let _ = stack.pop();
                        }
                        if let Some(rt) = ret {
                            let cat2 = matches!(
                                rt,
                                FieldType::Base(
                                    ristretto_classfile::BaseType::Long
                                        | ristretto_classfile::BaseType::Double
                                )
                            );
                            stack.push(if cat2 { SYM_CAT2 } else { SYM_CAT1 });
                        }
                    }
                }
                Instruction::Checkcast(_) => {
                    // Preserves stack top reference unchanged.
                }
                Instruction::Instanceof(_) => {
                    let _ = stack.pop();
                    stack.push(SYM_CAT1);
                }
                other => {
                    for loc in written_local(other).into_iter().flatten() {
                        local_syms.remove(&loc);
                    }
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
            match entry_states.get_mut(&succ) {
                None => {
                    entry_states.insert(succ, (stack.clone(), local_syms.clone(), iv_modified));
                    worklist.push(succ);
                }
                Some((existing_stack, existing_locals, existing_mod)) => {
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
                    let prev_local_len = existing_locals.len();
                    existing_locals.retain(|k, v| local_syms.get(k) == Some(v));
                    if existing_locals.len() != prev_local_len {
                        changed = true;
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
        .iter()
        .map(
            |(&(arr_source, iv_scale, inv_terms, inv_count), &(min_off, max_off))| {
                GuardedArrayRange {
                    arr_source,
                    iv_scale,
                    inv_terms,
                    inv_count,
                    min_off,
                    max_off,
                }
            },
        )
        .collect();
    guarded.sort_unstable_by_key(|g| (g.arr_source, g.iv_scale, g.inv_terms, g.inv_count));
    let mut invariant_arrays: Vec<ArraySource> = invariant_arr_set
        .into_iter()
        .filter(|arr| !guarded_arr_sources.contains(arr))
        .collect();
    invariant_arrays.sort_unstable();
    invariant_arrays.truncate(4);

    // Filter out fields already loaded by `bound`, `guarded`, or `invariant_arrays`.
    let mut already_loaded_fields: AHashSet<(usize, i32)> = AHashSet::default();
    if let LoopBound::InstanceField {
        obj_local,
        byte_offset,
    } = bound
    {
        already_loaded_fields.insert((obj_local, byte_offset));
    } else if let LoopBound::NestedInstanceField {
        obj_local,
        outer_offset,
        ..
    } = bound
    {
        already_loaded_fields.insert((obj_local, outer_offset));
    }
    for g in &guarded {
        if let ArraySource::Field {
            obj_local,
            byte_offset,
        } = g.arr_source
        {
            already_loaded_fields.insert((obj_local, byte_offset));
        }
    }
    for &src in &invariant_arrays {
        if let ArraySource::Field {
            obj_local,
            byte_offset,
        } = src
        {
            already_loaded_fields.insert((obj_local, byte_offset));
        }
    }
    let mut hoisted_fields: Vec<HoistedLoopField> = hoisted_field_map
        .into_iter()
        .filter(|(k, _)| !already_loaded_fields.contains(k))
        .map(|((obj_local, byte_offset), kind)| HoistedLoopField {
            obj_local,
            byte_offset,
            kind,
        })
        .collect();
    hoisted_fields.sort_unstable_by_key(|f| (f.obj_local, f.byte_offset));
    hoisted_fields.truncate(6);

    (guarded, invariant_arrays, hoisted_fields, elided_bcis)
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
