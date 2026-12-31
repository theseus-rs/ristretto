//! Legacy Java 1.4/1.5 `jsr`/`ret` subroutine expansion pre-pass.
//!
//! Expands reachable non-recursive `jsr`/`jsr_w` subroutines into per-call-site cloned copies
//! appended after the original bytecode while preserving exact byte offsets of every original
//! instruction outside the expanded subroutines. This allows all downstream fast-JIT passes
//! (stack analysis, escape analysis, reference liveness, loop RCE, inlining, and CLIF lowering)
//! to compile legacy `try/finally` methods (such as Xalan, FOP, and PMD) without adding
//! `returnAddress` dataflow complexity to every analysis pass.

use crate::HUGE_METHOD_BYTECODE_LIMIT;
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::attributes::{ExceptionTableEntry, Instruction};
use std::collections::VecDeque;

const MAX_JSR_ROUNDS: usize = 4;

/// Returns `true` if `instructions` contains any `jsr`, `jsr_w`, `ret`, or `ret_w` opcode.
#[inline]
#[must_use]
pub(crate) fn contains_jsr_or_ret(instructions: &[Instruction]) -> bool {
    instructions.iter().any(|ins| {
        matches!(
            ins,
            Instruction::Jsr(_)
                | Instruction::Jsr_w(_)
                | Instruction::Ret(_)
                | Instruction::Ret_w(_)
        )
    })
}

fn falls_through(ins: &Instruction) -> bool {
    !matches!(
        ins,
        Instruction::Goto(_)
            | Instruction::Goto_w(_)
            | Instruction::Tableswitch(_)
            | Instruction::Lookupswitch(_)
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

fn astore_slot(ins: &Instruction) -> Option<u16> {
    match *ins {
        Instruction::Astore_0 => Some(0),
        Instruction::Astore_1 => Some(1),
        Instruction::Astore_2 => Some(2),
        Instruction::Astore_3 => Some(3),
        Instruction::Astore(slot) => Some(u16::from(slot)),
        Instruction::Astore_w(slot) => Some(slot),
        _ => None,
    }
}

fn ret_slot(ins: &Instruction) -> Option<u16> {
    match *ins {
        Instruction::Ret(slot) => Some(u16::from(slot)),
        Instruction::Ret_w(slot) => Some(slot),
        _ => None,
    }
}

fn touches_local_slot(ins: &Instruction, target_slot: u16) -> bool {
    match *ins {
        Instruction::Iload_0
        | Instruction::Lload_0
        | Instruction::Fload_0
        | Instruction::Dload_0
        | Instruction::Aload_0
        | Instruction::Istore_0
        | Instruction::Lstore_0
        | Instruction::Fstore_0
        | Instruction::Dstore_0
        | Instruction::Astore_0 => target_slot == 0,
        Instruction::Iload_1
        | Instruction::Lload_1
        | Instruction::Fload_1
        | Instruction::Dload_1
        | Instruction::Aload_1
        | Instruction::Istore_1
        | Instruction::Lstore_1
        | Instruction::Fstore_1
        | Instruction::Dstore_1
        | Instruction::Astore_1 => target_slot == 1,
        Instruction::Iload_2
        | Instruction::Lload_2
        | Instruction::Fload_2
        | Instruction::Dload_2
        | Instruction::Aload_2
        | Instruction::Istore_2
        | Instruction::Lstore_2
        | Instruction::Fstore_2
        | Instruction::Dstore_2
        | Instruction::Astore_2 => target_slot == 2,
        Instruction::Iload_3
        | Instruction::Lload_3
        | Instruction::Fload_3
        | Instruction::Dload_3
        | Instruction::Aload_3
        | Instruction::Istore_3
        | Instruction::Lstore_3
        | Instruction::Fstore_3
        | Instruction::Dstore_3
        | Instruction::Astore_3 => target_slot == 3,
        Instruction::Iload(s)
        | Instruction::Lload(s)
        | Instruction::Fload(s)
        | Instruction::Dload(s)
        | Instruction::Aload(s)
        | Instruction::Istore(s)
        | Instruction::Lstore(s)
        | Instruction::Fstore(s)
        | Instruction::Dstore(s)
        | Instruction::Astore(s)
        | Instruction::Iinc(s, _) => u16::from(s) == target_slot,
        Instruction::Iload_w(s)
        | Instruction::Lload_w(s)
        | Instruction::Fload_w(s)
        | Instruction::Dload_w(s)
        | Instruction::Aload_w(s)
        | Instruction::Istore_w(s)
        | Instruction::Lstore_w(s)
        | Instruction::Fstore_w(s)
        | Instruction::Dstore_w(s)
        | Instruction::Astore_w(s)
        | Instruction::Iinc_w(s, _) => s == target_slot,
        _ => false,
    }
}

fn jsr_offset(ins: &Instruction) -> Option<i32> {
    match *ins {
        Instruction::Jsr(off) => Some(i32::from(off)),
        Instruction::Jsr_w(off) => Some(off),
        _ => None,
    }
}

/// Computes all instruction indices reachable from index `0` and exception handlers covering
/// reachable instructions, treating `jsr`/`jsr_w` as falling straight through to `idx + 1`
/// rather than entering the subroutine body.
fn compute_non_subroutine_reachable(
    code: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    idx_to_pc: &[usize],
    pc_to_idx: &AHashMap<usize, usize>,
) -> Option<Vec<bool>> {
    let n = code.len();
    let mut reachable = vec![false; n];
    let mut worklist = VecDeque::new();
    if n == 0 {
        return Some(reachable);
    }
    reachable[0] = true;
    worklist.push_back(0usize);

    loop {
        while let Some(idx) = worklist.pop_front() {
            let ins = &code[idx];
            if jsr_offset(ins).is_some() {
                let next = idx + 1;
                if next < n && !reachable[next] {
                    reachable[next] = true;
                    worklist.push_back(next);
                }
                continue;
            }
            let pc = idx_to_pc[idx];
            for off in ins.branch_offsets() {
                let target_pc = usize::try_from(i64::try_from(pc).ok()? + i64::from(off)).ok()?;
                let &target_idx = pc_to_idx.get(&target_pc)?;
                if !reachable[target_idx] {
                    reachable[target_idx] = true;
                    worklist.push_back(target_idx);
                }
            }
            if falls_through(ins) {
                let next = idx + 1;
                if next < n && !reachable[next] {
                    reachable[next] = true;
                    worklist.push_back(next);
                }
            }
        }

        let mut added = false;
        for entry in exception_table {
            let start = usize::from(entry.range_pc.start);
            let end = usize::from(entry.range_pc.end);
            let handler_pc = usize::from(entry.handler_pc);
            let Some(&handler_idx) = pc_to_idx.get(&handler_pc) else {
                continue;
            };
            if reachable[handler_idx] {
                continue;
            }
            let covers_reachable =
                (0..n).any(|i| reachable[i] && idx_to_pc[i] >= start && idx_to_pc[i] < end);
            if covers_reachable {
                reachable[handler_idx] = true;
                worklist.push_back(handler_idx);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    Some(reachable)
}

struct SubroutineInfo {
    entry_idx: usize,
    ret_var: u16,
    /// Sorted body instruction indices strictly excluding `entry_idx` (the `astore ret_var`).
    body_indices: Vec<usize>,
    body_set: AHashSet<usize>,
    has_nested_jsr: bool,
}

fn discover_subroutine(
    entry_idx: usize,
    code: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    idx_to_pc: &[usize],
    pc_to_idx: &AHashMap<usize, usize>,
    main_reachable: &[bool],
    all_sub_entries: &AHashSet<usize>,
) -> Option<SubroutineInfo> {
    if main_reachable[entry_idx] {
        return None;
    }
    let ret_var = astore_slot(&code[entry_idx])?;
    let first_body = entry_idx + 1;
    if first_body >= code.len() || main_reachable[first_body] {
        return None;
    }

    let mut body_set: AHashSet<usize> = AHashSet::default();
    let mut worklist = VecDeque::new();
    let mut has_nested_jsr = false;

    if first_body == entry_idx || all_sub_entries.contains(&first_body) {
        return None;
    }
    body_set.insert(first_body);
    worklist.push_back(first_body);

    loop {
        while let Some(idx) = worklist.pop_front() {
            let ins = &code[idx];
            if let Some(slot) = ret_slot(ins) {
                if slot != ret_var {
                    // Returning directly from an enclosing subroutine is not expanded.
                    return None;
                }
                continue;
            }
            if touches_local_slot(ins, ret_var) {
                return None;
            }
            let pc = idx_to_pc[idx];
            if let Some(off) = jsr_offset(ins) {
                let target_pc = usize::try_from(i64::try_from(pc).ok()? + i64::from(off)).ok()?;
                let &target_idx = pc_to_idx.get(&target_pc)?;
                if target_idx == entry_idx {
                    // Recursive jsr.
                    return None;
                }
                has_nested_jsr = true;
                let next = idx + 1;
                if next >= code.len() {
                    return None;
                }
                if !main_reachable[next] {
                    if next == entry_idx || all_sub_entries.contains(&next) {
                        return None;
                    }
                    if body_set.insert(next) {
                        worklist.push_back(next);
                    }
                }
                continue;
            }

            for off in ins.branch_offsets() {
                let target_pc = usize::try_from(i64::try_from(pc).ok()? + i64::from(off)).ok()?;
                let &target_idx = pc_to_idx.get(&target_pc)?;
                if main_reachable[target_idx] {
                    // External branch out of subroutine back into enclosing method.
                    continue;
                }
                if target_idx == entry_idx || all_sub_entries.contains(&target_idx) {
                    return None;
                }
                if body_set.insert(target_idx) {
                    worklist.push_back(target_idx);
                }
            }
            if falls_through(ins) {
                let next = idx + 1;
                if next < code.len() && !main_reachable[next] {
                    if next == entry_idx || all_sub_entries.contains(&next) {
                        return None;
                    }
                    if body_set.insert(next) {
                        worklist.push_back(next);
                    }
                }
            }
        }

        // Include any exception handler strictly covering instructions in this subroutine whose
        // handler also lies outside `main_reachable`.
        let mut added = false;
        for entry in exception_table {
            let start = usize::from(entry.range_pc.start);
            let end = usize::from(entry.range_pc.end);
            let handler_pc = usize::from(entry.handler_pc);
            let Some(&handler_idx) = pc_to_idx.get(&handler_pc) else {
                continue;
            };
            if main_reachable[handler_idx] || body_set.contains(&handler_idx) {
                continue;
            }
            let covers_sub = body_set
                .iter()
                .any(|&i| idx_to_pc[i] >= start && idx_to_pc[i] < end);
            if covers_sub {
                if handler_idx == entry_idx || all_sub_entries.contains(&handler_idx) {
                    return None;
                }
                body_set.insert(handler_idx);
                worklist.push_back(handler_idx);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let mut body_indices: Vec<usize> = body_set.iter().copied().collect();
    body_indices.sort_unstable();
    Some(SubroutineInfo {
        entry_idx,
        ret_var,
        body_indices,
        body_set,
        has_nested_jsr,
    })
}

fn patch_branch_targets(
    ins: &mut Instruction,
    ins_pc: usize,
    resolve_target_pc: impl Fn(usize) -> Option<usize>,
    orig_pc: usize,
    pc_to_idx: &AHashMap<usize, usize>,
) -> Option<()> {
    let remap_i16 = |off: i16| -> Option<i16> {
        let orig_target_pc = usize::try_from(i64::try_from(orig_pc).ok()? + i64::from(off)).ok()?;
        let &orig_target_idx = pc_to_idx.get(&orig_target_pc)?;
        let new_target_pc = resolve_target_pc(orig_target_idx)?;
        let delta = i64::try_from(new_target_pc).ok()? - i64::try_from(ins_pc).ok()?;
        i16::try_from(delta).ok()
    };
    let remap_i32 = |off: i32| -> Option<i32> {
        let orig_target_pc = usize::try_from(i64::try_from(orig_pc).ok()? + i64::from(off)).ok()?;
        let &orig_target_idx = pc_to_idx.get(&orig_target_pc)?;
        let new_target_pc = resolve_target_pc(orig_target_idx)?;
        let delta = i64::try_from(new_target_pc).ok()? - i64::try_from(ins_pc).ok()?;
        i32::try_from(delta).ok()
    };

    match ins {
        Instruction::Ifeq(off)
        | Instruction::Ifne(off)
        | Instruction::Iflt(off)
        | Instruction::Ifge(off)
        | Instruction::Ifgt(off)
        | Instruction::Ifle(off)
        | Instruction::If_icmpeq(off)
        | Instruction::If_icmpne(off)
        | Instruction::If_icmplt(off)
        | Instruction::If_icmpge(off)
        | Instruction::If_icmpgt(off)
        | Instruction::If_icmple(off)
        | Instruction::If_acmpeq(off)
        | Instruction::If_acmpne(off)
        | Instruction::Goto(off)
        | Instruction::Ifnull(off)
        | Instruction::Ifnonnull(off) => {
            *off = remap_i16(*off)?;
        }
        Instruction::Goto_w(off) => {
            *off = remap_i32(*off)?;
        }
        Instruction::Tableswitch(table) => {
            table.default = remap_i32(table.default)?;
            for off in &mut table.offsets {
                *off = remap_i32(*off)?;
            }
        }
        Instruction::Lookupswitch(table) => {
            table.default = remap_i32(table.default)?;
            for off in table.pairs.values_mut() {
                *off = remap_i32(*off)?;
            }
        }
        _ => {}
    }
    Some(())
}

/// Expands all reachable `jsr`/`jsr_w`/`ret`/`ret_w` subroutines into equivalent `goto`-based
/// bytecode with exact exception-table preservation.
///
/// Returns `Some((expanded_code, expanded_exception_table))` on success, or `None` if the method
/// uses unsupported subroutine patterns (e.g. recursive `jsr`, abnormal outer-`ret`, non-`astore`
/// entry, or exceeds `HUGE_METHOD_BYTECODE_LIMIT`).
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "self-contained multi-round JSR subroutine expansion keeping offset invariants local"
)]
pub(crate) fn expand_jsr_subroutines(
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
) -> Option<(Vec<Instruction>, Vec<ExceptionTableEntry>)> {
    if !contains_jsr_or_ret(instructions) {
        return None;
    }

    let mut code = instructions.to_vec();
    let mut ex_table = exception_table.to_vec();

    for _round in 0..MAX_JSR_ROUNDS {
        if !contains_jsr_or_ret(&code) {
            return Some((code, ex_table));
        }

        let n = code.len();
        let mut idx_to_pc = Vec::with_capacity(n);
        let mut pc_to_idx = AHashMap::with_capacity(n);
        let mut total_bytes = 0usize;
        for (idx, ins) in code.iter().enumerate() {
            idx_to_pc.push(total_bytes);
            pc_to_idx.insert(total_bytes, idx);
            total_bytes += ins.byte_len(total_bytes);
        }
        if total_bytes >= HUGE_METHOD_BYTECODE_LIMIT {
            return None;
        }

        let main_reachable =
            compute_non_subroutine_reachable(&code, &ex_table, &idx_to_pc, &pc_to_idx)?;

        // Collect all JSR call sites (both in main code and inside outer subroutines).
        let mut jsr_sites: Vec<(usize, usize, usize)> = Vec::new();
        let mut all_sub_entries: AHashSet<usize> = AHashSet::default();
        for (idx, ins) in code.iter().enumerate() {
            if let Some(off) = jsr_offset(ins) {
                let pc = idx_to_pc[idx];
                let target_pc = usize::try_from(i64::try_from(pc).ok()? + i64::from(off)).ok()?;
                let &target_idx = pc_to_idx.get(&target_pc)?;
                let ret_idx = idx + 1;
                if ret_idx >= n {
                    return None;
                }
                jsr_sites.push((idx, target_idx, ret_idx));
                all_sub_entries.insert(target_idx);
            }
        }

        // Discover every subroutine entry and check which ones are leaf subroutines (no nested jsr).
        let mut subs: AHashMap<usize, SubroutineInfo> = AHashMap::default();
        for &sub_entry in &all_sub_entries {
            let info = discover_subroutine(
                sub_entry,
                &code,
                &ex_table,
                &idx_to_pc,
                &pc_to_idx,
                &main_reachable,
                &all_sub_entries,
            )?;
            subs.insert(sub_entry, info);
        }

        let leaf_entries: AHashSet<usize> = subs
            .iter()
            .filter_map(|(&entry, info)| (!info.has_nested_jsr).then_some(entry))
            .collect();

        if leaf_entries.is_empty() {
            if all_sub_entries.is_empty() {
                // Only unreachable stray `ret` instructions remain; replace with `Nop`s.
                let mut cleaned = Vec::with_capacity(code.len());
                let mut pc = 0usize;
                for ins in &code {
                    let len = ins.byte_len(pc);
                    if matches!(ins, Instruction::Ret(_) | Instruction::Ret_w(_)) {
                        if main_reachable[pc_to_idx[&pc]] {
                            return None;
                        }
                        for _ in 0..len {
                            cleaned.push(Instruction::Nop);
                        }
                    } else {
                        cleaned.push(ins.clone());
                    }
                    pc += len;
                }
                code = cleaned;
                continue;
            }
            // Cycle among subroutines (mutually recursive JSR).
            return None;
        }

        // Verify leaf subroutines have disjoint bodies (both among leaf subroutines and against
        // every non-leaf enclosing subroutine) so replacing dead bodies with Nops and stripping
        // handlers inside `dead_indices` cannot corrupt outer subroutines.
        let mut dead_indices: AHashSet<usize> = AHashSet::default();
        for &leaf in &leaf_entries {
            let info = &subs[&leaf];
            if !dead_indices.insert(info.entry_idx) {
                return None;
            }
            for &bi in &info.body_indices {
                if !dead_indices.insert(bi) {
                    return None;
                }
            }
        }
        for (&sub_entry, info) in &subs {
            if leaf_entries.contains(&sub_entry) {
                continue;
            }
            if dead_indices.contains(&info.entry_idx)
                || info.body_indices.iter().any(|bi| dead_indices.contains(bi))
            {
                return None;
            }
        }

        // Append one cloned copy of the leaf subroutine per call site, preserving exact byte
        // offsets for every instruction in `[0..total_bytes)`.
        let mut appended: Vec<Instruction> = Vec::new();
        let mut appended_ex: Vec<ExceptionTableEntry> = Vec::new();
        let mut append_pc = total_bytes;
        let mut site_rewrites: AHashMap<usize, usize> = AHashMap::default();

        for &(call_idx, target_idx, ret_idx) in &jsr_sites {
            if !leaf_entries.contains(&target_idx) {
                continue;
            }
            // Skip JSR sites that live inside a dead leaf body (cannot happen for leaves,
            // defensive check).
            if dead_indices.contains(&call_idx) {
                return None;
            }
            let info = &subs[&target_idx];
            let ret_pc = idx_to_pc[ret_idx];

            if info.body_indices.is_empty() {
                return None;
            }

            // Build the cloned instruction stream for this call site.
            // Each entry records `(orig_idx_if_any, placeholder_ins, is_ret_goto)`.
            let mut clone_items: Vec<(Option<usize>, Instruction, bool)> =
                Vec::with_capacity(info.body_indices.len() + 2);
            let mut orig_to_local: AHashMap<usize, usize> =
                AHashMap::with_capacity(info.body_indices.len());

            for (pos, &orig_idx) in info.body_indices.iter().enumerate() {
                let local_idx = clone_items.len();
                orig_to_local.insert(orig_idx, local_idx);
                let orig_ins = &code[orig_idx];
                if ret_slot(orig_ins).is_some() {
                    clone_items.push((Some(orig_idx), Instruction::Goto(0), true));
                } else {
                    clone_items.push((Some(orig_idx), orig_ins.clone(), false));
                    if falls_through(orig_ins) {
                        let next_orig = orig_idx + 1;
                        let next_in_order = info.body_indices.get(pos + 1).copied();
                        if next_in_order != Some(next_orig) && next_orig < n {
                            // Explicit jump to preserve non-contiguous or external fallthrough.
                            clone_items.push((None, Instruction::Goto(0), false));
                        }
                    }
                }
            }

            // Assign exact PCs inside this appended copy (accounting for switch padding).
            let mut local_pcs: Vec<usize> = Vec::with_capacity(clone_items.len() + 1);
            let mut cur_pc = append_pc;
            for (_, ins, _) in &clone_items {
                local_pcs.push(cur_pc);
                cur_pc += ins.byte_len(cur_pc);
            }
            local_pcs.push(cur_pc);
            if cur_pc >= HUGE_METHOD_BYTECODE_LIMIT {
                return None;
            }

            let first_local = *orig_to_local.get(&(info.entry_idx + 1))?;
            let copy_entry_pc = local_pcs[first_local];
            site_rewrites.insert(call_idx, copy_entry_pc);

            let resolve_target_pc = |orig_target_idx: usize| -> Option<usize> {
                if let Some(&lidx) = orig_to_local.get(&orig_target_idx) {
                    Some(local_pcs[lidx])
                } else {
                    idx_to_pc.get(orig_target_idx).copied()
                }
            };

            // Patch all branch offsets inside the cloned copy.
            let mut prev_orig_for_synthetic: Option<usize> = None;
            for (local_idx, (orig_idx_opt, ins, is_ret_goto)) in clone_items.iter_mut().enumerate()
            {
                let ins_pc = local_pcs[local_idx];
                if *is_ret_goto {
                    let delta = i64::try_from(ret_pc).ok()? - i64::try_from(ins_pc).ok()?;
                    *ins = Instruction::Goto(i16::try_from(delta).ok()?);
                } else if let Some(orig_idx) = *orig_idx_opt {
                    prev_orig_for_synthetic = Some(orig_idx);
                    patch_branch_targets(
                        ins,
                        ins_pc,
                        resolve_target_pc,
                        idx_to_pc[orig_idx],
                        &pc_to_idx,
                    )?;
                } else {
                    // Synthetic fallthrough Goto inserted after `prev_orig`.
                    let target_orig = prev_orig_for_synthetic? + 1;
                    let target_pc = resolve_target_pc(target_orig)?;
                    let delta = i64::try_from(target_pc).ok()? - i64::try_from(ins_pc).ok()?;
                    *ins = Instruction::Goto(i16::try_from(delta).ok()?);
                }
            }

            // Duplicate exception table entries covering any contiguous sub-range of this copy.
            for entry in &ex_table {
                let start = usize::from(entry.range_pc.start);
                let end = usize::from(entry.range_pc.end);
                let handler_pc = usize::from(entry.handler_pc);
                let Some(&handler_orig_idx) = pc_to_idx.get(&handler_pc) else {
                    continue;
                };
                let new_handler_pc = resolve_target_pc(handler_orig_idx)?;
                let mut range_start_local: Option<usize> = None;
                for (local_idx, (orig_idx_opt, _, _)) in clone_items.iter().enumerate() {
                    let covered = orig_idx_opt
                        .is_some_and(|oi| idx_to_pc[oi] >= start && idx_to_pc[oi] < end);
                    if covered {
                        if range_start_local.is_none() {
                            range_start_local = Some(local_idx);
                        }
                    } else if let Some(rs) = range_start_local.take() {
                        appended_ex.push(ExceptionTableEntry {
                            range_pc: u16::try_from(local_pcs[rs]).ok()?
                                ..u16::try_from(local_pcs[local_idx]).ok()?,
                            handler_pc: u16::try_from(new_handler_pc).ok()?,
                            catch_type: entry.catch_type,
                        });
                    }
                }
                if let Some(rs) = range_start_local {
                    appended_ex.push(ExceptionTableEntry {
                        range_pc: u16::try_from(local_pcs[rs]).ok()?
                            ..u16::try_from(local_pcs[clone_items.len()]).ok()?,
                        handler_pc: u16::try_from(new_handler_pc).ok()?,
                        catch_type: entry.catch_type,
                    });
                }
            }

            appended.extend(clone_items.into_iter().map(|(_, ins, _)| ins));
            append_pc = cur_pc;
        }

        // Rebuild original region with exact byte-length preservation:
        // - Rewritten `Jsr(i16)` -> `Goto(i16)` (both 3 bytes)
        // - Rewritten `Jsr_w(i32)` -> `Goto_w(i32)` (both 5 bytes)
        // - Dead leaf subroutine instructions -> exact same number of 1-byte `Nop`s
        let mut rebuilt = Vec::with_capacity(code.len() + appended.len());
        for (idx, ins) in code.iter().enumerate() {
            let pc = idx_to_pc[idx];
            if let Some(&target_pc) = site_rewrites.get(&idx) {
                let delta = i64::try_from(target_pc).ok()? - i64::try_from(pc).ok()?;
                match ins {
                    Instruction::Jsr(_) => {
                        rebuilt.push(Instruction::Goto(i16::try_from(delta).ok()?));
                    }
                    Instruction::Jsr_w(_) => {
                        rebuilt.push(Instruction::Goto_w(i32::try_from(delta).ok()?));
                    }
                    _ => return None,
                }
            } else if dead_indices.contains(&idx) {
                let len = ins.byte_len(pc);
                for _ in 0..len {
                    rebuilt.push(Instruction::Nop);
                }
            } else {
                rebuilt.push(ins.clone());
            }
        }
        rebuilt.extend(appended);

        // Retain original exception table entries except those whose handler was inside a now-dead
        // leaf subroutine, then append the duplicated entries for each cloned copy.
        let mut new_ex_table: Vec<ExceptionTableEntry> = ex_table
            .into_iter()
            .filter(|entry| {
                let hpc = usize::from(entry.handler_pc);
                pc_to_idx
                    .get(&hpc)
                    .is_none_or(|&hidx| !dead_indices.contains(&hidx))
            })
            .collect();
        new_ex_table.extend(appended_ex);

        code = rebuilt;
        ex_table = new_ex_table;
    }

    (!contains_jsr_or_ret(&code)).then_some((code, ex_table))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_flow_graph;
    use cranelift::codegen::ir::Function;
    use cranelift::prelude::{FunctionBuilder, FunctionBuilderContext};
    use ristretto_classfile::ConstantPool;

    #[test]
    fn expands_classic_try_finally_jsr_ret() {
        // Models Xalan `BasicTestIterator.nextNode()` try/finally shape:
        //   0: iconst_1
        //   1: istore_1
        //   2: jsr 18         (pc 2 -> 20; ret_pc = 5)
        //   5: iload_1
        //   6: ireturn
        //   7: astore_2       (catch-all handler)
        //   8: jsr 12         (pc 8 -> 20; ret_pc = 11)
        //  11: aload_2
        //  12: athrow
        //  13..19: padding (unreachable)
        //  20: astore_3       (subroutine entry)
        //  21: iinc 1, 1
        //  24: ret 3
        let code = vec![
            Instruction::Iconst_1,   // 0
            Instruction::Istore_1,   // 1
            Instruction::Jsr(11),    // 2..5 -> 13
            Instruction::Iload_1,    // 5
            Instruction::Ireturn,    // 6
            Instruction::Astore_2,   // 7
            Instruction::Jsr(5),     // 8..11 -> 13
            Instruction::Aload_2,    // 11
            Instruction::Athrow,     // 12
            Instruction::Astore_3,   // 13 (subroutine entry)
            Instruction::Iinc(1, 1), // 14..17
            Instruction::Ret(3),     // 17..19
        ];
        let ex_table = vec![
            ExceptionTableEntry {
                range_pc: 0..5,
                handler_pc: 7,
                catch_type: 0,
            },
            ExceptionTableEntry {
                range_pc: 7..11,
                handler_pc: 7,
                catch_type: 0,
            },
        ];

        let (expanded, new_ex) =
            expand_jsr_subroutines(&code, &ex_table).expect("should expand try/finally");
        assert!(!contains_jsr_or_ret(&expanded));
        assert_eq!(new_ex.len(), 2);

        // Verify CFG stack analysis succeeds cleanly on the expanded bytecode.
        let cp = ConstantPool::new();
        let mut func = Function::new();
        let mut fb_ctx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fb_ctx);
        let (_, blocks, _) = control_flow_graph::get_blocks_for_ptr(
            &mut fb,
            &cp,
            &expanded,
            &new_ex,
            cranelift::prelude::types::I64,
        )
        .expect("valid CFG");
        assert!(blocks.contains_key(&0));
        assert!(blocks.contains_key(&5));
        assert!(blocks.contains_key(&7));
        assert!(blocks.contains_key(&11));
    }

    #[test]
    fn expands_xalan_style_branching_finally_with_three_callers() {
        // Models Xalan `BasicTestIterator.nextNode()` with internal branch to `ret` and 3 callers:
        //  0: iload_0
        //  1: ifeq +9 -> 10
        //  4: iconst_1
        //  5: istore_1
        //  6: jsr +21 -> 27 (ret 9)
        //  9: iload_1
        // 10: ireturn        (WAIT: make two distinct return paths)
        let code = vec![
            Instruction::Iload_0,    // 0
            Instruction::Ifeq(11),   // 1..4 -> 12
            Instruction::Iconst_1,   // 4
            Instruction::Istore_1,   // 5
            Instruction::Jsr(22),    // 6..9 -> 28
            Instruction::Iload_1,    // 9
            Instruction::Ireturn,    // 10
            Instruction::Nop,        // 11
            Instruction::Iconst_2,   // 12
            Instruction::Istore_1,   // 13
            Instruction::Jsr(14),    // 14..17 -> 28
            Instruction::Iload_1,    // 17
            Instruction::Ireturn,    // 18
            Instruction::Astore_2,   // 19 (catch-all)
            Instruction::Jsr(8),     // 20..23 -> 28
            Instruction::Aload_2,    // 23
            Instruction::Athrow,     // 24
            Instruction::Nop,        // 25
            Instruction::Nop,        // 26
            Instruction::Nop,        // 27
            Instruction::Astore_3,   // 28 (finally entry)
            Instruction::Iload_0,    // 29
            Instruction::Ifeq(6),    // 30..33 -> 36 (ret 3)
            Instruction::Iinc(1, 5), // 33..36
            Instruction::Ret(3),     // 36..38
        ];
        let ex_table = vec![
            ExceptionTableEntry {
                range_pc: 0..9,
                handler_pc: 19,
                catch_type: 0,
            },
            ExceptionTableEntry {
                range_pc: 12..17,
                handler_pc: 19,
                catch_type: 0,
            },
            ExceptionTableEntry {
                range_pc: 19..23,
                handler_pc: 19,
                catch_type: 0,
            },
        ];
        let (expanded, new_ex) =
            expand_jsr_subroutines(&code, &ex_table).expect("should expand branching finally");
        assert!(!contains_jsr_or_ret(&expanded));
        assert_eq!(new_ex.len(), 3);
        let cp = ConstantPool::new();
        let mut func = Function::new();
        let mut fb_ctx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fb_ctx);
        let (_, blocks, _) = control_flow_graph::get_blocks_for_ptr(
            &mut fb,
            &cp,
            &expanded,
            &new_ex,
            cranelift::prelude::types::I64,
        )
        .expect("valid CFG");
        assert!(blocks.contains_key(&0));
        assert!(blocks.contains_key(&9));
        assert!(blocks.contains_key(&17));
        assert!(blocks.contains_key(&19));
        assert!(blocks.contains_key(&23));
    }

    #[test]
    fn expands_nested_jsr_subroutines() {
        // Outer subroutine calls inner subroutine:
        //  0: iconst_0
        //  1: istore_1
        //  2: jsr +5 -> 7  (ret 5)
        //  5: iload_1
        //  6: ireturn
        //  7: astore_2     (outer sub)
        //  8: iinc 1, 1    (8..11)
        // 11: jsr +5 -> 16 (ret 14)
        // 14: ret 2        (14..16)
        // 16: astore_3     (inner sub)
        // 17: iinc 1, 2    (17..20)
        // 20: ret 3        (20..22)
        let code = vec![
            Instruction::Iconst_0,   // 0
            Instruction::Istore_1,   // 1
            Instruction::Jsr(5),     // 2..5 -> 7
            Instruction::Iload_1,    // 5
            Instruction::Ireturn,    // 6
            Instruction::Astore_2,   // 7
            Instruction::Iinc(1, 1), // 8..11
            Instruction::Jsr(5),     // 11..14 -> 16
            Instruction::Ret(2),     // 14..16
            Instruction::Astore_3,   // 16
            Instruction::Iinc(1, 2), // 17..20
            Instruction::Ret(3),     // 20..22
        ];
        let (expanded, new_ex) =
            expand_jsr_subroutines(&code, &[]).expect("should expand nested jsr");
        assert!(!contains_jsr_or_ret(&expanded));
        let cp = ConstantPool::new();
        let mut func = Function::new();
        let mut fb_ctx = FunctionBuilderContext::new();
        let mut fb = FunctionBuilder::new(&mut func, &mut fb_ctx);
        control_flow_graph::get_blocks_for_ptr(
            &mut fb,
            &cp,
            &expanded,
            &new_ex,
            cranelift::prelude::types::I64,
        )
        .expect("valid nested CFG");
    }

    #[test]
    fn rejects_recursive_jsr() {
        let code = vec![
            Instruction::Jsr(4),   // 0..3 -> 4
            Instruction::Return,   // 3
            Instruction::Astore_0, // 4
            Instruction::Jsr(-1),  // 5..8 -> 4 (recursive!)
            Instruction::Ret(0),   // 8..10
        ];
        assert!(expand_jsr_subroutines(&code, &[]).is_none());
    }

    #[test]
    fn rejects_subroutine_whose_first_body_is_main_reachable() {
        // `entry_idx` (pc 7: astore_3) is reached only via `jsr`, while `entry_idx + 1`
        // (pc 8: iinc 1, 1) is also reachable from main code via `ifeq -> 8`.
        // Must reject rather than silently dropping the subroutine body.
        let code = vec![
            Instruction::Iload_0,    // 0
            Instruction::Ifeq(7),    // 1..4 -> 8 (makes first_body main_reachable!)
            Instruction::Jsr(3),     // 4..7 -> 7
            Instruction::Astore_3,   // 7 (subroutine entry)
            Instruction::Iinc(1, 1), // 8..11 (first_body, also main_reachable)
            Instruction::Iload_1,    // 11
            Instruction::Ireturn,    // 12
        ];
        assert!(expand_jsr_subroutines(&code, &[]).is_none());
    }

    #[test]
    fn rejects_leaf_subroutine_overlapping_outer_subroutine_handler() {
        // Outer non-leaf subroutine A (pc 7) calls leaf subroutine B (pc 16), and a shared
        // non-main-reachable exception handler H (pc 22) covers both A's body and B's body.
        // Round 1 must reject instead of NOPing H and stripping A's exception handler.
        let code = vec![
            Instruction::Iconst_0,   // 0
            Instruction::Istore_1,   // 1
            Instruction::Jsr(5),     // 2..5 -> 7
            Instruction::Iload_1,    // 5
            Instruction::Ireturn,    // 6
            Instruction::Astore_2,   // 7 (outer sub A entry)
            Instruction::Iinc(1, 1), // 8..11
            Instruction::Jsr(5),     // 11..14 -> 16 (nested jsr B)
            Instruction::Ret(2),     // 14..16
            Instruction::Astore_3,   // 16 (leaf sub B entry)
            Instruction::Iinc(1, 2), // 17..20
            Instruction::Ret(3),     // 20..22
            Instruction::Athrow,     // 22 (shared non-main-reachable handler H)
        ];
        let ex_table = vec![ExceptionTableEntry {
            range_pc: 8..20,
            handler_pc: 22,
            catch_type: 0,
        }];
        assert!(expand_jsr_subroutines(&code, &ex_table).is_none());
    }
}
