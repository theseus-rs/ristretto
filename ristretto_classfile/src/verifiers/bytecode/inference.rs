//! # Type Inference Verifier (Slow Path)
//!
//! This module implements the classic type-inference bytecode verifier that uses iterative dataflow
//! analysis. This is the fallback verifier for older class files (pre-Java 6) or when
//! `StackMapTable` verification fails.
//!
//! # Algorithm Overview
//!
//! 1. Initialize frames for method entry and exception handlers
//! 2. Use worklist-based dataflow analysis
//! 3. At merge points, compute LUB (Least Upper Bound) of incoming types
//! 4. Iterate until fixpoint is reached
//!
//! # When Used
//!
//! - Class files with major version < 50 (pre-Java 6)
//! - When version 50.0 type checking fails
//!
//! Configuration cannot bypass mandatory type checking for later versions.
//!
//! # Performance Note
//!
//! This verifier is slower than the fast path due to iterative merging.
//! It should only be used when necessary.
//!
//! # References
//!
//! - [JVMS §4.10.2 - Verification by Type Inference](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.2)

use crate::JAVA_7;
use crate::attributes::{Attribute, ExceptionTableEntry, Instruction};
use crate::class_file::ClassFile;
use crate::method::Method;
use crate::method_access_flags::MethodAccessFlags;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::control_flow::{
    CodeInfo, Worklist, compute_successors, validate_exception_table, visit_explicit_successors,
};
use crate::verifiers::bytecode::diagnostics::VerificationTrace;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers;
use crate::verifiers::bytecode::handlers::references::ConstantPoolResolver;
use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType, JavaStr};
use ahash::AHashMap;

#[cfg(test)]
thread_local! {
    static FRAME_TABLE_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LIVENESS_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The implicit method entry frame and explicit stack map frames in bytecode order.
type StackMapFrames = (Frame, Vec<(u16, Frame)>);

/// Dense instruction-index -> entry-slot table; stays empty for straight-line code.
///
/// Slot `0` is always reserved for method entry (instruction index `0`). Every non-zero
/// control-flow target receives a compact dense slot `1..entries_len` so `InferenceState`
/// stores frames in a flat `Vec<Option<Frame>>` instead of a hash map.
struct ControlFlowTargets {
    slot_by_idx: Vec<u32>,
    entry_is_target: bool,
    target_count: usize,
    entries_len: usize,
}

impl ControlFlowTargets {
    const fn new() -> Self {
        Self {
            slot_by_idx: Vec::new(),
            entry_is_target: false,
            target_count: 0,
            entries_len: 1,
        }
    }

    const fn is_empty(&self) -> bool {
        self.target_count == 0
    }

    const fn len(&self) -> usize {
        self.target_count
    }

    const fn entries_len(&self) -> usize {
        self.entries_len
    }

    fn contains(&self, index: usize) -> bool {
        if index == 0 {
            self.entry_is_target
        } else {
            self.slot_by_idx
                .get(index)
                .is_some_and(|&slot| slot != u32::MAX)
        }
    }

    fn entry_slot(&self, index: usize) -> Option<usize> {
        if index == 0 {
            Some(0)
        } else {
            self.slot_by_idx
                .get(index)
                .copied()
                .filter(|&slot| slot != u32::MAX)
                .map(|slot| slot as usize)
        }
    }

    fn mark(&mut self, index: usize, code_len: usize) {
        if index == 0 {
            if !self.entry_is_target {
                self.entry_is_target = true;
                self.target_count += 1;
            }
            return;
        }
        if self.slot_by_idx.is_empty() {
            self.slot_by_idx.resize(code_len, u32::MAX);
        }
        if let Some(slot) = self.slot_by_idx.get_mut(index)
            && *slot == u32::MAX
            && let Ok(dense) = u32::try_from(self.entries_len)
        {
            *slot = dense;
            self.entries_len += 1;
            self.target_count += 1;
        }
    }
}

/// Returns `true` if executing `instruction` can modify `frame.locals` or `frame.this_uninitialized`.
#[inline]
const fn instruction_may_modify_locals(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Istore(_)
            | Instruction::Istore_w(_)
            | Instruction::Istore_0
            | Instruction::Istore_1
            | Instruction::Istore_2
            | Instruction::Istore_3
            | Instruction::Lstore(_)
            | Instruction::Lstore_w(_)
            | Instruction::Lstore_0
            | Instruction::Lstore_1
            | Instruction::Lstore_2
            | Instruction::Lstore_3
            | Instruction::Fstore(_)
            | Instruction::Fstore_w(_)
            | Instruction::Fstore_0
            | Instruction::Fstore_1
            | Instruction::Fstore_2
            | Instruction::Fstore_3
            | Instruction::Dstore(_)
            | Instruction::Dstore_w(_)
            | Instruction::Dstore_0
            | Instruction::Dstore_1
            | Instruction::Dstore_2
            | Instruction::Dstore_3
            | Instruction::Astore(_)
            | Instruction::Astore_w(_)
            | Instruction::Astore_0
            | Instruction::Astore_1
            | Instruction::Astore_2
            | Instruction::Astore_3
            | Instruction::Iinc(_, _)
            | Instruction::Iinc_w(_, _)
            | Instruction::New(_)
            | Instruction::Invokespecial(_)
    )
}

/// Exception table entry pre-resolved to instruction index and lazily validated catch type.
struct ResolvedHandler {
    range_pc: std::ops::Range<u16>,
    handler_pc: u16,
    catch_type: u16,
    handler_idx: Option<usize>,
    handler_slot: Option<usize>,
    exception_type: Option<VerificationType>,
}

fn is_subroutine_instruction(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Jsr(_) | Instruction::Jsr_w(_) | Instruction::Ret(_) | Instruction::Ret_w(_)
    )
}

#[inline]
fn set_live_slot(bits: &mut [u64], slot: usize, max_locals: usize) {
    if slot < max_locals
        && let Some(word) = bits.get_mut(slot / 64)
    {
        *word |= 1u64 << (slot % 64);
    }
}

#[inline]
fn clear_live_slot(bits: &mut [u64], slot: usize, max_locals: usize) {
    if slot < max_locals
        && let Some(word) = bits.get_mut(slot / 64)
    {
        *word &= !(1u64 << (slot % 64));
    }
}

#[inline]
fn is_live_slot(bits: &[u64], slot: usize) -> bool {
    bits.get(slot / 64)
        .is_some_and(|word| (*word & (1u64 << (slot % 64))) != 0)
}

type LocalSlotAccess = Option<(usize, bool)>;
type LocalUseDef = (LocalSlotAccess, LocalSlotAccess);

fn prune_frame_dead_locals(frame: &mut Frame, param_slots: usize, live_bits: &[u64]) {
    let mut slot = param_slots;
    while let Some(vtype) = frame.locals.get(slot) {
        let is_cat2 = vtype.is_category2();
        let keep = matches!(
            vtype,
            VerificationType::Top | VerificationType::UninitializedThis
        ) || is_live_slot(live_bits, slot);
        if !keep {
            if let Some(entry) = frame.locals.get_mut(slot) {
                *entry = VerificationType::Top;
            }
            if is_cat2 && let Some(next_entry) = frame.locals.get_mut(slot + 1) {
                *next_entry = VerificationType::Top;
            }
        }
        slot += if is_cat2 { 2 } else { 1 };
    }
}

struct LivenessCfg<'a> {
    code: &'a [Instruction],
    // Block numbers follow bytecode order. Bit rows use the dense frame slots,
    // which instead follow the order targets were discovered.
    block_starts: &'a [usize],
    falls: &'a [bool],
    succ_starts: &'a [usize],
    succ_targets: &'a [usize],
    branch_predecessors: &'a [Vec<usize>],
    handlers: &'a [(usize, usize, usize)],
    targets: &'a ControlFlowTargets,
    entries: &'a [Option<Frame>],
    param_slots: usize,
    max_locals: usize,
    words: usize,
}

impl LivenessCfg<'_> {
    fn enqueue_predecessors(
        &self,
        block: usize,
        index: usize,
        slot: usize,
        pending: &mut Worklist,
    ) {
        if let Some(prev) = index.checked_sub(1)
            && self.falls.get(prev) == Some(&true)
        {
            pending.add(block - 1);
        }
        if let Some(preds) = self.branch_predecessors.get(slot) {
            for &pred in preds {
                pending.add(pred);
            }
        }
        // A protected region can start or end in the middle of a block.
        for &(start, end, handler) in self.handlers {
            if handler == slot {
                let first = self.block_starts.partition_point(|&i| i <= start) - 1;
                let after = self.block_starts.partition_point(|&i| i < end);
                for pred in (first..after).rev() {
                    pending.add(pred);
                }
            }
        }
    }
}

fn or_live_row(buf: &mut [u64], live_in: &[u64], row_idx: usize, words: usize) {
    let base = row_idx * words;
    if let Some(row) = live_in.get(base..base + words) {
        for (dst, src) in buf.iter_mut().zip(row) {
            *dst |= *src;
        }
    }
}

fn preserve_interior_slots(frame: &Frame, param_slots: usize, max_locals: usize, buf: &mut [u64]) {
    let mut highest = None;
    let mut slot = param_slots;
    while let Some(vtype) = frame.locals.get(slot) {
        let is_cat2 = vtype.is_category2();
        if !matches!(vtype, VerificationType::Top)
            && (matches!(vtype, VerificationType::UninitializedThis) || is_live_slot(buf, slot))
        {
            highest = Some(slot);
        }
        slot += if is_cat2 { 2 } else { 1 };
    }
    let Some(hi) = highest else {
        return;
    };
    let mut slot = param_slots;
    while slot < hi {
        let Some(vtype) = frame.locals.get(slot) else {
            break;
        };
        let is_cat2 = vtype.is_category2();
        if !matches!(vtype, VerificationType::Top) {
            set_live_slot(buf, slot, max_locals);
            if is_cat2 {
                set_live_slot(buf, slot + 1, max_locals);
            }
        }
        slot += if is_cat2 { 2 } else { 1 };
    }
}

fn transfer_liveness(cfg: &LivenessCfg<'_>, i: usize, live_in: &[u64], buf: &mut [u64]) {
    #[cfg(test)]
    LIVENESS_VISITS.update(|count| count + 1);
    if cfg.falls.get(i) != Some(&true) {
        buf.fill(0);
    }
    if let (Some(&start), Some(&end)) = (cfg.succ_starts.get(i), cfg.succ_starts.get(i + 1))
        && let Some(targets) = cfg.succ_targets.get(start..end)
    {
        for &t in targets {
            or_live_row(buf, live_in, t, cfg.words);
        }
    }
    if let Some(instr) = cfg.code.get(i) {
        let (used, defined) = local_use_def(instr);
        if let Some((slot, wide)) = defined {
            clear_live_slot(buf, slot, cfg.max_locals);
            if wide {
                clear_live_slot(buf, slot + 1, cfg.max_locals);
            }
        }
        if let Some((slot, wide)) = used {
            set_live_slot(buf, slot, cfg.max_locals);
            if wide {
                set_live_slot(buf, slot + 1, cfg.max_locals);
            }
        }
    }
    for &(start_idx, end_idx, handler_slot) in cfg.handlers {
        if start_idx <= i && i < end_idx {
            or_live_row(buf, live_in, handler_slot, cfg.words);
        }
    }
}

fn propagate_local_liveness(
    cfg: &LivenessCfg<'_>,
    live_in: &mut [u64],
    buf: &mut [u64],
    include_interior: bool,
    keep_target_bits: Option<&[u64]>,
) {
    let mut pending = Worklist::new(cfg.block_starts.len());
    for block in (0..cfg.block_starts.len()).rev() {
        pending.add(block);
    }
    while let Some(block) = pending.pop() {
        let Some(&start) = cfg.block_starts.get(block) else {
            continue;
        };
        let Some(slot) = cfg.targets.entry_slot(start) else {
            continue;
        };
        let end = cfg
            .block_starts
            .get(block + 1)
            .copied()
            .unwrap_or(cfg.code.len());
        // Within a block the only incoming edge is fallthrough. Carry that
        // successor's live set in the scratch row and save only the entry.
        buf.fill(0);
        if let Some(next) = cfg.targets.entry_slot(end) {
            or_live_row(buf, live_in, next, cfg.words);
        }
        for i in (start..end).rev() {
            transfer_liveness(cfg, i, live_in, buf);
        }
        if cfg.targets.contains(start) {
            if let Some(keep) = keep_target_bits {
                or_live_row(buf, keep, slot, cfg.words);
            }
            if include_interior && let Some(Some(frame)) = cfg.entries.get(slot) {
                preserve_interior_slots(frame, cfg.param_slots, cfg.max_locals, buf);
            }
        }
        let base = slot * cfg.words;
        if let Some(cur) = live_in.get_mut(base..base + cfg.words)
            && cur != buf
        {
            cur.copy_from_slice(buf);
            cfg.enqueue_predecessors(block, start, slot, &mut pending);
        }
    }
}

fn compact_effective_locals<'a>(
    frame: &'a Frame,
    param_slots: usize,
    live_bits: Option<&[u64]>,
    out: &mut Vec<(&'a VerificationType, usize)>,
) {
    out.clear();
    let mut slot = 0usize;
    while let Some(vtype) = frame.locals.get(slot) {
        let is_cat2 = vtype.is_category2();
        let kept = slot < param_slots
            || matches!(
                vtype,
                VerificationType::Top | VerificationType::UninitializedThis
            )
            || live_bits.is_none_or(|bits| is_live_slot(bits, slot));
        if kept {
            out.push((vtype, slot));
            slot += if is_cat2 { 2 } else { 1 };
        } else {
            out.push((&VerificationType::Top, slot));
            if is_cat2 {
                if slot + 1 < frame.locals.len() {
                    out.push((&VerificationType::Top, slot + 1));
                }
                slot += 2;
            } else {
                slot += 1;
            }
        }
    }
    while matches!(out.last(), Some((VerificationType::Top, _))) {
        out.pop();
    }
}

fn stack_compact_len_le_1(stack: &[VerificationType]) -> bool {
    match stack {
        [] | [_] => true,
        [first, _] => first.is_category2(),
        _ => false,
    }
}

/// Preserve dead trailing locals at target frames when the unpruned inferred frame already
/// matches the preceding stack-map frame's locals, avoiding unnecessary `FullFrame` chop/append
/// churn (for example, early `return`/`throw` blocks and exception handlers) while keeping all
/// backward-propagated invariants sound.
fn preserve_frame_delta_locals(
    cfg: &LivenessCfg<'_>,
    initial: &Frame,
    live_in: &mut [u64],
    buf: &mut [u64],
) {
    let code_len = cfg.code.len();
    let mut prev_locals: Vec<(&VerificationType, usize)> = Vec::with_capacity(cfg.max_locals);
    let mut cur_locals: Vec<(&VerificationType, usize)> = Vec::with_capacity(cfg.max_locals);
    let mut pinned: Vec<u64> = Vec::new();

    for _round in 0..2 {
        compact_effective_locals(initial, cfg.param_slots, None, &mut prev_locals);
        let mut seeded = false;

        for index in 0..code_len {
            if !cfg.targets.contains(index) {
                continue;
            }
            let Some(entry_slot) = cfg.targets.entry_slot(index) else {
                continue;
            };
            let Some(Some(raw_frame)) = cfg.entries.get(entry_slot) else {
                continue;
            };
            let base = entry_slot * cfg.words;
            let Some(row) = live_in.get(base..base + cfg.words) else {
                continue;
            };
            compact_effective_locals(raw_frame, cfg.param_slots, Some(row), &mut cur_locals);

            if cur_locals.len() < prev_locals.len()
                && prev_locals.get(..cur_locals.len()) == Some(cur_locals.as_slice())
            {
                let mut best_match = cur_locals.len();
                for (j, &(prev_ty, prev_slot)) in
                    prev_locals.iter().enumerate().skip(cur_locals.len())
                {
                    let raw_ty = raw_frame.locals.get(prev_slot);
                    if matches!(prev_ty, VerificationType::Top) {
                        if !matches!(raw_ty, Some(VerificationType::Top) | None) {
                            break;
                        }
                    } else if raw_ty == Some(prev_ty) {
                        best_match = j + 1;
                    } else {
                        break;
                    }
                }

                let stack_le_1 = stack_compact_len_le_1(&raw_frame.stack);
                let stack_empty = raw_frame.stack.is_empty();
                let want_extend = best_match > cur_locals.len()
                    && ((stack_le_1 && best_match == prev_locals.len())
                        || (stack_empty
                            && prev_locals.len() - cur_locals.len() > 3
                            && prev_locals.len() - best_match <= 3));

                if want_extend && let Some(ext) = prev_locals.get(cur_locals.len()..best_match) {
                    if pinned.is_empty() {
                        pinned.resize(cfg.entries.len() * cfg.words, 0);
                    }
                    if let (Some(row_mut), Some(pin_mut)) = (
                        live_in.get_mut(base..base + cfg.words),
                        pinned.get_mut(base..base + cfg.words),
                    ) {
                        seeded |= pin_preserved_slots(
                            ext,
                            cfg.param_slots,
                            cfg.max_locals,
                            row_mut,
                            pin_mut,
                        );
                    }
                    cur_locals.extend_from_slice(ext);
                }
            }

            std::mem::swap(&mut prev_locals, &mut cur_locals);
        }

        if !seeded {
            break;
        }
        propagate_local_liveness(cfg, live_in, buf, true, Some(&pinned));
    }
}

fn pin_preserved_slots(
    ext: &[(&VerificationType, usize)],
    param_slots: usize,
    max_locals: usize,
    row_mut: &mut [u64],
    pin_mut: &mut [u64],
) -> bool {
    let mut seeded = false;
    for &(prev_ty, prev_slot) in ext {
        if matches!(prev_ty, VerificationType::Top) || prev_slot < param_slots {
            continue;
        }
        set_live_slot(row_mut, prev_slot, max_locals);
        set_live_slot(pin_mut, prev_slot, max_locals);
        if prev_ty.is_category2() {
            set_live_slot(row_mut, prev_slot + 1, max_locals);
            set_live_slot(pin_mut, prev_slot + 1, max_locals);
        }
        seeded = true;
    }
    seeded
}

/// Returns `(used, defined)` local slot info as `(slot, is_category2)` for an instruction.
const fn local_use_def(instruction: &Instruction) -> LocalUseDef {
    match instruction {
        Instruction::Iload_0 | Instruction::Fload_0 | Instruction::Aload_0 => {
            (Some((0, false)), None)
        }
        Instruction::Iload_1 | Instruction::Fload_1 | Instruction::Aload_1 => {
            (Some((1, false)), None)
        }
        Instruction::Iload_2 | Instruction::Fload_2 | Instruction::Aload_2 => {
            (Some((2, false)), None)
        }
        Instruction::Iload_3 | Instruction::Fload_3 | Instruction::Aload_3 => {
            (Some((3, false)), None)
        }
        Instruction::Iload(i) | Instruction::Fload(i) | Instruction::Aload(i) => {
            (Some((*i as usize, false)), None)
        }
        Instruction::Iload_w(i) | Instruction::Fload_w(i) | Instruction::Aload_w(i) => {
            (Some((*i as usize, false)), None)
        }
        Instruction::Lload_0 | Instruction::Dload_0 => (Some((0, true)), None),
        Instruction::Lload_1 | Instruction::Dload_1 => (Some((1, true)), None),
        Instruction::Lload_2 | Instruction::Dload_2 => (Some((2, true)), None),
        Instruction::Lload_3 | Instruction::Dload_3 => (Some((3, true)), None),
        Instruction::Lload(i) | Instruction::Dload(i) => (Some((*i as usize, true)), None),
        Instruction::Lload_w(i) | Instruction::Dload_w(i) => (Some((*i as usize, true)), None),
        Instruction::Iinc(i, _) => (Some((*i as usize, false)), Some((*i as usize, false))),
        Instruction::Iinc_w(i, _) => (Some((*i as usize, false)), Some((*i as usize, false))),
        Instruction::Istore_0 | Instruction::Fstore_0 | Instruction::Astore_0 => {
            (None, Some((0, false)))
        }
        Instruction::Istore_1 | Instruction::Fstore_1 | Instruction::Astore_1 => {
            (None, Some((1, false)))
        }
        Instruction::Istore_2 | Instruction::Fstore_2 | Instruction::Astore_2 => {
            (None, Some((2, false)))
        }
        Instruction::Istore_3 | Instruction::Fstore_3 | Instruction::Astore_3 => {
            (None, Some((3, false)))
        }
        Instruction::Istore(i) | Instruction::Fstore(i) | Instruction::Astore(i) => {
            (None, Some((*i as usize, false)))
        }
        Instruction::Istore_w(i) | Instruction::Fstore_w(i) | Instruction::Astore_w(i) => {
            (None, Some((*i as usize, false)))
        }
        Instruction::Lstore_0 | Instruction::Dstore_0 => (None, Some((0, true))),
        Instruction::Lstore_1 | Instruction::Dstore_1 => (None, Some((1, true))),
        Instruction::Lstore_2 | Instruction::Dstore_2 => (None, Some((2, true))),
        Instruction::Lstore_3 | Instruction::Dstore_3 => (None, Some((3, true))),
        Instruction::Lstore(i) | Instruction::Dstore(i) => (None, Some((*i as usize, true))),
        Instruction::Lstore_w(i) | Instruction::Dstore_w(i) => (None, Some((*i as usize, true))),
        _ => (None, None),
    }
}

/// Only method entry and control-flow targets need saved frames. Reachability
/// is tracked separately so dead code can still be reported at its first byte.
struct InferenceState {
    entries: Vec<Option<Frame>>,
    reached: Vec<bool>,
    worklist: Worklist,
    iterations: usize,
}

fn unreachable_code(offset: u16) -> VerifyError {
    VerifyError::VerifyError(format!(
        "Cannot infer stack map for unreachable code at offset {offset}"
    ))
}

/// Type inference verifier using iterative dataflow analysis.
///
/// This verifier implements the classic verification algorithm that computes
/// types via iterative merging at control flow merge points.
pub struct InferenceVerifier<'a, 'b, C: VerificationContext> {
    /// The class file containing the method.
    class_file: &'a ClassFile<'a>,
    /// The method being verified.
    method: &'b Method,
    /// The verification context for type hierarchy checks.
    context: &'b C,
    /// Verifier configuration.
    config: &'b VerifierConfig,
    /// The bytecode instructions.
    code: &'b Vec<Instruction>,
    /// Exception table entries.
    exception_table: &'b Vec<ExceptionTableEntry>,
    /// Maximum operand stack depth.
    max_stack: u16,
    /// Maximum number of local variables.
    max_locals: u16,
    /// Code information for control flow analysis.
    code_info: CodeInfo,
    /// Pre-converted method parameter verification types.
    parameters: Vec<VerificationType>,
    /// Total parameter local slots (including `this` for instance methods).
    param_slots: usize,
    /// Pre-converted method return verification type.
    return_type: Option<VerificationType>,
    /// Class file major version.
    major_version: u16,
    /// The current class name.
    current_class: &'a JavaStr,
    /// The method name.
    method_name: &'a JavaStr,
    /// Per-class interning cache for `ClassName`s shared across methods in `StackMapEncoder`.
    name_cache: AHashMap<&'a JavaStr, ClassName>,
    /// Verification trace (for verbose mode).
    trace: VerificationTrace,
}

impl<C: VerificationContext> std::fmt::Debug for InferenceVerifier<'_, '_, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InferenceVerifier")
            .field("current_class", &self.current_class)
            .field("method_name", &self.method_name)
            .field("max_stack", &self.max_stack)
            .field("max_locals", &self.max_locals)
            .field("major_version", &self.major_version)
            .finish_non_exhaustive()
    }
}

impl<'a, 'b, C: VerificationContext> InferenceVerifier<'a, 'b, C> {
    /// Creates a new inference verifier.
    ///
    /// # Errors
    ///
    /// Returns an error if the method's code cannot be processed.
    #[cfg(test)]
    pub fn new(
        class_file: &'a ClassFile<'a>,
        method: &'b Method,
        context: &'b C,
        config: &'b VerifierConfig,
    ) -> Result<Self> {
        Self::with_code_info(class_file, method, context, config, None)
    }

    pub(crate) fn with_code_info(
        class_file: &'a ClassFile<'a>,
        method: &'b Method,
        context: &'b C,
        config: &'b VerifierConfig,
        code_info: Option<CodeInfo>,
    ) -> Result<Self> {
        Self::with_code_info_and_cache(
            class_file,
            method,
            context,
            config,
            code_info,
            AHashMap::default(),
        )
    }

    pub(crate) fn with_code_info_and_cache(
        class_file: &'a ClassFile<'a>,
        method: &'b Method,
        context: &'b C,
        config: &'b VerifierConfig,
        code_info: Option<CodeInfo>,
        mut name_cache: AHashMap<&'a JavaStr, ClassName>,
    ) -> Result<Self> {
        // Extract Code attribute
        let (code, max_stack, max_locals, _, exception_table) = method
            .attributes
            .iter()
            .find_map(|attr| match attr {
                Attribute::Code {
                    code,
                    max_stack,
                    max_locals,
                    attributes,
                    exception_table,
                    ..
                } => Some((code, *max_stack, *max_locals, attributes, exception_table)),
                _ => None,
            })
            .ok_or_else(|| {
                VerifyError::ClassFormatError("Method has no Code attribute".to_string())
            })?;

        let code_info = match code_info {
            Some(info) => info,
            None => CodeInfo::from_code(code)?,
        };

        // Get class and method names
        let current_class = class_file
            .constant_pool
            .try_get_class(class_file.this_class)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let method_name = class_file
            .constant_pool
            .try_get_utf8(method.name_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        // Parse method descriptor once without intermediate FieldType allocations
        let descriptor = class_file
            .constant_pool
            .try_get_utf8(method.descriptor_index)
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

        let mut parameters = Vec::new();
        let mut param_err: Option<VerifyError> = None;
        let (desc_param_slots, return_field) =
            FieldType::scan_method_descriptor_borrowed(descriptor, |parsed| {
                if param_err.is_none() {
                    match VerificationType::from_parsed_field_with(parsed, &mut |name| {
                        ClassName::intern_or_static(&mut name_cache, name)
                    }) {
                        Ok(vt) => parameters.push(vt),
                        Err(e) => param_err = Some(e),
                    }
                }
            })
            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
        if let Some(err) = param_err {
            return Err(err);
        }
        let return_type = match return_field {
            Some(ret) => Some(VerificationType::from_parsed_field_with(
                ret,
                &mut |name| ClassName::intern_or_static(&mut name_cache, name),
            )?),
            None => None,
        };
        let has_receiver = !method.access_flags.contains(MethodAccessFlags::STATIC)
            && method_name != CLASS_INITIALIZER_NAME;
        let param_slots = usize::from(has_receiver) + usize::from(desc_param_slots);

        // Get major version
        let major_version = class_file.version.major();

        let trace = VerificationTrace::new(config.verbose() || config.trace());

        Ok(Self {
            class_file,
            method,
            context,
            config,
            code,
            exception_table,
            max_stack,
            max_locals,
            code_info,
            parameters,
            param_slots,
            return_type,
            major_version,
            current_class,
            method_name,
            name_cache,
            trace,
        })
    }

    pub(crate) fn into_name_cache(self) -> AHashMap<&'a JavaStr, ClassName> {
        self.name_cache
    }

    #[inline]
    fn intern_name(&mut self, name: &'a JavaStr) -> ClassName {
        ClassName::intern_or_static(&mut self.name_cache, name)
    }

    /// Verifies the method using type inference.
    ///
    /// # Errors
    ///
    /// Returns an error if verification fails.
    pub fn verify(&mut self) -> Result<()> {
        validate_exception_table(self.exception_table, &self.code_info)?;
        if self.has_subroutines() {
            if self.major_version >= JAVA_7.major()
                || !self
                    .config
                    .flags
                    .contains(super::config::VerifierFlags::ALLOW_JSR_RET)
            {
                return Err(VerifyError::VerifyError(
                    "Legacy subroutines are disabled".to_string(),
                ));
            }
            return self.verify_subroutines();
        }

        let initial = self.create_initial_frame()?;
        let targets = self.control_flow_targets()?;
        self.infer_frames(initial, &targets)?;
        Ok(())
    }

    /// Infer frames after the generator validates the Code metadata, including
    /// exception ranges and handler targets. Omit the table for straight-line code.
    pub(super) fn infer_stack_map_frames(&mut self) -> Result<Option<StackMapFrames>> {
        self.infer_stack_map_frames_inner(false)
    }

    /// Infer frames and prune dead non-parameter local slots at branch/handler targets so
    /// the encoded `StackMapTable` uses compact `SameFrame`/`ChopFrame` deltas instead of
    /// retaining stale block-scoped locals.
    pub(super) fn infer_stack_map_frames_pruned(&mut self) -> Result<Option<StackMapFrames>> {
        self.infer_stack_map_frames_inner(true)
    }

    fn infer_stack_map_frames_inner(
        &mut self,
        prune_dead_locals: bool,
    ) -> Result<Option<StackMapFrames>> {
        let targets = self.collect_targets(true)?;
        let initial = self.create_initial_frame()?;
        if targets.is_empty() && !self.code.is_empty() {
            self.verify_straight_line(initial)?;
            return Ok(None);
        }

        let mut inferred = self.infer_frames(initial.clone(), &targets)?;
        for (&offset, &reached) in self.code_info.offsets().iter().zip(&inferred.reached) {
            if !reached {
                return Err(unreachable_code(offset));
            }
        }
        let param_slots = self.param_slots;
        let has_prunable_locals = prune_dead_locals
            && usize::from(self.max_locals) > param_slots
            && inferred.entries.iter().enumerate().any(|(slot, frame)| {
                let is_target_slot = slot > 0 || targets.entry_is_target;
                is_target_slot
                    && frame.as_ref().is_some_and(|f| {
                        f.locals
                            .get(param_slots..)
                            .is_some_and(|tail| tail.iter().any(|t| !t.is_top()))
                    })
            });
        let liveness = if has_prunable_locals {
            Some(self.compute_local_liveness(&initial, &targets, &inferred.entries, param_slots)?)
        } else {
            None
        };
        let mut entries = Vec::with_capacity(targets.len());
        for (index, &offset) in self.code_info.offsets().iter().enumerate() {
            if targets.contains(index)
                && let Some(slot) = targets.entry_slot(index)
            {
                let mut frame = inferred
                    .entries
                    .get_mut(slot)
                    .and_then(Option::take)
                    .ok_or_else(|| {
                        VerifyError::VerifyError(format!(
                            "Missing inferred stack map frame at offset {offset}"
                        ))
                    })?;
                if let Some((live_in, words)) = &liveness
                    && let Some(row) = live_in.get(slot * *words..(slot + 1) * *words)
                {
                    prune_frame_dead_locals(&mut frame, param_slots, row);
                }
                entries.push((offset, frame));
            }
        }
        Ok(Some((initial, entries)))
    }

    /// Backward local-slot liveness fixpoint over CFG + exception-handler edges, followed by
    /// interior-slot fill propagation and frame-delta preservation so dead trailing slots are
    /// chopped cleanly without turning `SameFrame`/`SameLocals1StackItemFrame`/`ChopFrame`
    /// sequences into `FullFrame` ping-pong.
    fn compute_local_liveness(
        &self,
        initial: &Frame,
        targets: &ControlFlowTargets,
        entries: &[Option<Frame>],
        param_slots: usize,
    ) -> Result<(Vec<u64>, usize)> {
        let code_len = self.code.len();
        let max_locals = usize::from(self.max_locals);
        let words = max_locals.div_ceil(64).max(1);

        let mut block_starts = Vec::with_capacity(targets.entries_len());
        let mut succ_starts = Vec::with_capacity(code_len + 1);
        let mut succ_targets = Vec::new();
        let mut branch_predecessors = vec![Vec::new(); targets.entries_len()];
        let mut falls = vec![false; code_len];
        for (index, (&offset, instruction)) in
            self.code_info.offsets().iter().zip(self.code).enumerate()
        {
            if index == 0 || targets.contains(index) {
                block_starts.push(index);
            }
            let block = block_starts.len() - 1;
            succ_starts.push(succ_targets.len());
            let next_offset = self.next_offset(index);
            let falls_through = visit_explicit_successors(
                offset,
                instruction,
                next_offset,
                &self.code_info,
                |target| {
                    if let Some(tidx) = self.code_info.index_at(target)
                        && let Some(slot) = targets.entry_slot(tidx)
                    {
                        succ_targets.push(slot);
                        if let Some(preds) = branch_predecessors.get_mut(slot)
                            && preds.last() != Some(&block)
                        {
                            preds.push(block);
                        }
                    }
                    Ok(())
                },
            )?;
            if let Some(slot) = falls.get_mut(index) {
                *slot = falls_through && index + 1 < code_len;
            }
        }
        succ_starts.push(succ_targets.len());

        let mut handlers = Vec::with_capacity(self.exception_table.len());
        let code_length = self.code_info.code_length();
        for handler in self.exception_table {
            let Some(start_idx) = self.code_info.index_at(handler.range_pc.start) else {
                continue;
            };
            let end_idx = if handler.range_pc.end >= code_length {
                code_len
            } else {
                let Some(idx) = self.code_info.index_at(handler.range_pc.end) else {
                    continue;
                };
                idx
            };
            let Some(handler_slot) = self
                .code_info
                .index_at(handler.handler_pc)
                .and_then(|index| targets.entry_slot(index))
            else {
                continue;
            };
            if start_idx < end_idx {
                handlers.push((start_idx, end_idx, handler_slot));
            }
        }

        let mut live_in = vec![0u64; targets.entries_len() * words];
        let mut buf = vec![0u64; words];
        let liveness_cfg = LivenessCfg {
            code: self.code,
            block_starts: &block_starts,
            falls: &falls,
            succ_starts: &succ_starts,
            succ_targets: &succ_targets,
            branch_predecessors: &branch_predecessors,
            handlers: &handlers,
            targets,
            entries,
            param_slots,
            max_locals,
            words,
        };

        // Pass 1: exact backward liveness. Pass 2: interior-slot preservation closure.
        propagate_local_liveness(&liveness_cfg, &mut live_in, &mut buf, false, None);
        propagate_local_liveness(&liveness_cfg, &mut live_in, &mut buf, true, None);
        // Pass 3: preserve dead trailing locals that already match the preceding stack-map
        // frame so early return/throw/catch targets encode as SameFrame/SameLocals1StackItemFrame/
        // ChopFrame instead of chopping >3 locals into FullFrame ping-pong.
        preserve_frame_delta_locals(&liveness_cfg, initial, &mut live_in, &mut buf);

        Ok((live_in, words))
    }

    /// No branch or handler can revisit an instruction, so move one frame through the method.
    fn verify_straight_line(&mut self, mut frame: Frame) -> Result<()> {
        let code_len = self.code.len();
        for index in 0..code_len {
            let offset = self
                .code_info
                .offset_at(index)
                .ok_or_else(|| VerifyError::VerifyError("Missing frame".to_string()))?;
            let instruction = self
                .code
                .get(index)
                .ok_or_else(|| VerifyError::VerifyError("Missing frame".to_string()))?;
            self.trace.log_anchor(offset, &frame);
            self.execute_instruction_body(offset, instruction, &mut frame)?;
            let next_offset = self.next_offset(index);
            let falls_through = visit_explicit_successors(
                offset,
                instruction,
                next_offset,
                &self.code_info,
                |_| Ok(()),
            )?;
            if !falls_through && let Some(unreachable) = self.code_info.offset_at(index + 1) {
                return Err(unreachable_code(unreachable));
            }
        }
        Ok(())
    }

    /// Find targets before the walk so a fallthrough into a later backedge target
    /// preserves the incoming state even before that backedge is encountered.
    fn control_flow_targets(&self) -> Result<ControlFlowTargets> {
        self.collect_targets(false)
    }

    fn collect_targets(&self, reject_subroutines: bool) -> Result<ControlFlowTargets> {
        let mut targets = ControlFlowTargets::new();
        let code_len = self.code.len();
        for (&offset, instruction) in self.code_info.offsets().iter().zip(self.code) {
            if reject_subroutines && is_subroutine_instruction(instruction) {
                return Err(VerifyError::VerifyError(
                    "Legacy subroutines (jsr/ret) are not supported in StackMapTable".to_string(),
                ));
            }
            for relative in instruction.branch_offsets() {
                let target = self.code_info.branch_target(offset, relative)?;
                let index = self
                    .code_info
                    .index_at(target)
                    .ok_or_else(|| VerifyError::InvalidInstructionOffset(u32::from(target)))?;
                targets.mark(index, code_len);
            }
        }
        for handler in self.exception_table {
            let index = self.code_info.index_at(handler.handler_pc).ok_or_else(|| {
                VerifyError::InvalidInstructionOffset(u32::from(handler.handler_pc))
            })?;
            targets.mark(index, code_len);
        }
        Ok(targets)
    }

    /// Pre-resolves exception table entries to handler indices and target slots once per method.
    fn build_resolved_handlers(&self, targets: &ControlFlowTargets) -> Vec<ResolvedHandler> {
        let mut resolved = Vec::with_capacity(self.exception_table.len());
        for handler in self.exception_table {
            let handler_idx = self.code_info.index_at(handler.handler_pc);
            let handler_slot = handler_idx.and_then(|idx| targets.entry_slot(idx));
            resolved.push(ResolvedHandler {
                range_pc: handler.range_pc.clone(),
                handler_pc: handler.handler_pc,
                catch_type: handler.catch_type,
                handler_idx,
                handler_slot,
                exception_type: None,
            });
        }
        resolved
    }

    /// Stream through each block, queuing a target only when its entry state changes.
    fn infer_frames(
        &mut self,
        initial_frame: Frame,
        targets: &ControlFlowTargets,
    ) -> Result<InferenceState> {
        if self.code.is_empty() {
            return Err(VerifyError::VerifyError(
                "Missing initial instruction".to_string(),
            ));
        }
        #[cfg(test)]
        FRAME_TABLE_BUILDS.update(|count| count + 1);
        let mut entries = vec![None; targets.entries_len()];
        let mut scratch_frame =
            Frame::new(usize::from(self.max_locals), usize::from(self.max_stack));
        if let Some(slot) = entries.get_mut(0) {
            *slot = Some(initial_frame);
        }
        let mut handlers = self.build_resolved_handlers(targets);
        let mut last_merged_gen = vec![0u32; handlers.len()];
        let mut state = InferenceState {
            entries,
            reached: vec![false; self.code.len()],
            worklist: Worklist::new(self.code.len()),
            iterations: 0,
        };
        state.worklist.add(0);
        while let Some(start) = state.worklist.pop() {
            self.infer_block_with(
                start,
                targets,
                &mut state,
                &mut scratch_frame,
                &mut handlers,
                &mut last_merged_gen,
            )?;
        }
        Ok(state)
    }

    #[cfg(test)]
    fn infer_block(
        &mut self,
        start: usize,
        targets: &ControlFlowTargets,
        state: &mut InferenceState,
    ) -> Result<()> {
        let mut scratch_frame =
            Frame::new(usize::from(self.max_locals), usize::from(self.max_stack));
        let mut handlers = self.build_resolved_handlers(targets);
        let mut last_merged_gen = vec![0u32; handlers.len()];
        self.infer_block_with(
            start,
            targets,
            state,
            &mut scratch_frame,
            &mut handlers,
            &mut last_merged_gen,
        )
    }

    /// Walk fallthrough instructions until another saved entry or a terminating transfer.
    fn infer_block_with(
        &mut self,
        start: usize,
        targets: &ControlFlowTargets,
        state: &mut InferenceState,
        frame: &mut Frame,
        handlers: &mut [ResolvedHandler],
        last_merged_gen: &mut [u32],
    ) -> Result<()> {
        let max_iterations = self
            .config
            .max_inference_iterations
            .saturating_mul(self.code.len());

        // Slice first so starting a block never walks the preceding instructions.
        let Some(start_slot) = targets.entry_slot(start) else {
            return Err(VerifyError::VerifyError("Missing frame".to_string()));
        };
        let Some(entry) = state.entries.get(start_slot).and_then(Option::as_ref) else {
            return Err(VerifyError::VerifyError("Missing frame".to_string()));
        };
        frame.clone_from_frame(entry);
        let has_handlers = !handlers.is_empty();
        let mut locals_gen: u32 = 1;
        if has_handlers {
            last_merged_gen.fill(0);
        }

        let code_len = self.code.len();
        for index in start..code_len {
            let offset = self
                .code_info
                .offset_at(index)
                .ok_or_else(|| VerifyError::VerifyError("Missing frame".to_string()))?;
            let instruction = self
                .code
                .get(index)
                .ok_or_else(|| VerifyError::VerifyError("Missing frame".to_string()))?;
            if index != start && targets.contains(index) {
                self.merge_entry_index(
                    index,
                    frame,
                    targets,
                    &mut state.entries,
                    &mut state.worklist,
                )?;
                break;
            }
            state.iterations += 1;
            if state.iterations > max_iterations {
                return Err(VerifyError::VerifyError(format!(
                    "Type inference exceeded maximum iterations ({max_iterations})"
                )));
            }

            if let Some(visited) = state.reached.get_mut(index) {
                *visited = true;
            }
            self.trace.log_anchor(offset, frame);
            // Handlers see the state before the instruction consumes its operands.
            if has_handlers {
                self.process_exception_handlers_fast(
                    offset,
                    instruction,
                    frame,
                    handlers,
                    locals_gen,
                    last_merged_gen,
                    &mut state.entries,
                    &mut state.worklist,
                )?;
            }
            self.execute_instruction_body(offset, instruction, frame)?;
            if has_handlers && instruction_may_modify_locals(instruction) {
                locals_gen = locals_gen.wrapping_add(1);
                if locals_gen == 0 {
                    last_merged_gen.fill(0);
                    locals_gen = 1;
                }
            }
            let next_offset = self.next_offset(index);
            let falls_through = visit_explicit_successors(
                offset,
                instruction,
                next_offset,
                &self.code_info,
                |target| {
                    self.merge_entry(
                        target,
                        frame,
                        targets,
                        &mut state.entries,
                        &mut state.worklist,
                    )
                },
            )?;
            if !falls_through {
                break;
            }
        }
        Ok(())
    }

    fn merge_entry(
        &self,
        offset: u16,
        incoming: &Frame,
        targets: &ControlFlowTargets,
        entries: &mut [Option<Frame>],
        worklist: &mut Worklist,
    ) -> Result<()> {
        let index = self
            .code_info
            .index_at(offset)
            .ok_or_else(|| VerifyError::InvalidInstructionOffset(u32::from(offset)))?;
        self.merge_entry_index(index, incoming, targets, entries, worklist)
    }

    fn merge_entry_index(
        &self,
        index: usize,
        incoming: &Frame,
        targets: &ControlFlowTargets,
        entries: &mut [Option<Frame>],
        worklist: &mut Worklist,
    ) -> Result<()> {
        let slot = targets
            .entry_slot(index)
            .ok_or_else(|| VerifyError::VerifyError("Missing target slot".to_string()))?;
        let entry = entries
            .get_mut(slot)
            .ok_or_else(|| VerifyError::VerifyError("Missing target slot".to_string()))?;
        if let Some(existing) = entry.as_mut() {
            if existing.merge(incoming, self.context)? {
                worklist.add(index);
            }
        } else {
            *entry = Some(incoming.clone());
            worklist.add(index);
        }
        Ok(())
    }

    fn has_subroutines(&self) -> bool {
        self.code.iter().any(is_subroutine_instruction)
    }

    /// Analyze each legacy subroutine in its calling context, keeping return addresses distinct.
    fn verify_subroutines(&mut self) -> Result<()> {
        use std::collections::HashMap;
        type State = (u16, Vec<(u16, u16)>);
        let mut frames: HashMap<State, Frame> = HashMap::new();
        let entry = (0, Vec::new());
        frames.insert(entry.clone(), self.create_initial_frame()?);
        let mut pending = vec![entry];
        let limit = self
            .config
            .max_inference_iterations
            .saturating_mul(self.code.len().max(1));
        let mut iterations = 0;
        while let Some((offset, calls)) = pending.pop() {
            iterations += 1;
            if iterations > limit {
                return Err(VerifyError::VerifyError(
                    "Subroutine inference exceeded iteration limit".to_string(),
                ));
            }
            let before = frames
                .get(&(offset, calls.clone()))
                .cloned()
                .ok_or_else(|| VerifyError::VerifyError("Missing subroutine frame".to_string()))?;
            let mut next_calls = calls.clone();
            let (output, successors) =
                self.execute_subroutine_instruction(offset, before.clone(), &mut next_calls)?;
            let mut edges: Vec<_> = successors
                .into_iter()
                .map(|pc| ((pc, next_calls.clone()), output.clone()))
                .collect();
            for handler in self.exception_table {
                if !handler.range_pc.contains(&offset) {
                    continue;
                }
                let mut frame = before.clone();
                frame.clear_stack();
                super::constraints::invalidate_constructor_receiver(
                    self.class_file,
                    self.code,
                    &self.code_info,
                    offset,
                    &before,
                    &mut frame,
                )?;
                let exception = if handler.catch_type == 0 {
                    VerificationType::java_lang_throwable()
                } else {
                    let class_name = self
                        .class_file
                        .constant_pool
                        .try_get_class(handler.catch_type)?;
                    VerificationType::Object(self.intern_name(class_name))
                };
                if !exception
                    .is_assignable_to(&VerificationType::java_lang_throwable(), self.context)?
                {
                    return Err(VerifyError::VerifyError("Invalid catch type".to_string()));
                }
                frame.push(exception)?;
                edges.push(((handler.handler_pc, calls.clone()), frame));
            }
            for (key, frame) in edges {
                if !self.code_info.is_valid_offset(key.0) {
                    return Err(VerifyError::VerifyError(
                        "Invalid subroutine target".to_string(),
                    ));
                }
                if let Some(existing) = frames.get_mut(&key) {
                    if existing.merge(&frame, self.context)? {
                        pending.push(key);
                    }
                } else {
                    frames.insert(key.clone(), frame);
                    pending.push(key);
                }
            }
        }
        Ok(())
    }

    /// Executes an instruction, updating the subroutine calls and returning the frame and successors.
    fn execute_subroutine_instruction(
        &mut self,
        offset: u16,
        mut frame: Frame,
        calls: &mut Vec<(u16, u16)>,
    ) -> Result<(Frame, Vec<u16>)> {
        let index = self
            .code_info
            .index_at(offset)
            .ok_or_else(|| VerifyError::VerifyError("Invalid instruction boundary".to_string()))?;
        let instruction = self.code.get(index).ok_or_else(|| {
            VerifyError::VerifyError("Invalid subroutine instruction".to_string())
        })?;
        let successors = match instruction {
            Instruction::Jsr(_) | Instruction::Jsr_w(_) => {
                if frame
                    .locals
                    .iter()
                    .chain(&frame.stack)
                    .any(VerificationType::is_uninitialized)
                {
                    return Err(VerifyError::VerifyError(
                        "jsr cannot execute with an uninitialized reference".to_string(),
                    ));
                }
                let target = match instruction {
                    Instruction::Jsr(target) => {
                        self.code_info.branch_target(offset, i32::from(*target))?
                    }
                    Instruction::Jsr_w(target) => self.code_info.branch_target(offset, *target)?,
                    _ => {
                        return Err(VerifyError::VerifyError("Invalid subroutine".to_string()));
                    }
                };
                let next = self.code_info.offset_at(index + 1).ok_or_else(|| {
                    VerifyError::VerifyError("Invalid subroutine return address".to_string())
                })?;
                if next >= self.code_info.code_length()
                    || calls.iter().any(|(entry, _)| *entry == target)
                {
                    return Err(VerifyError::VerifyError(
                        "Recursive subroutine or invalid return address".to_string(),
                    ));
                }
                frame.push(VerificationType::ReturnAddress(next))?;
                calls.push((target, next));
                vec![target]
            }
            Instruction::Ret(index) => {
                let (_, target) = calls.pop().ok_or_else(|| {
                    VerifyError::VerifyError("ret outside a subroutine".to_string())
                })?;
                if *frame.get_local(u16::from(*index))? != VerificationType::ReturnAddress(target) {
                    return Err(VerifyError::VerifyError("Invalid ret local".to_string()));
                }
                vec![target]
            }
            Instruction::Ret_w(index) => {
                let (_, target) = calls.pop().ok_or_else(|| {
                    VerifyError::VerifyError("ret outside a subroutine".to_string())
                })?;
                if *frame.get_local(*index)? != VerificationType::ReturnAddress(target) {
                    return Err(VerifyError::VerifyError("Invalid ret local".to_string()));
                }
                vec![target]
            }
            _ => {
                let (after, successors, _) =
                    self.execute_instruction(offset, index, instruction, frame)?;
                frame = after;
                successors
            }
        };
        Ok((frame, successors))
    }

    /// Creates the initial frame for the method.
    fn create_initial_frame(&mut self) -> Result<Frame> {
        let mut frame = Frame::new(self.max_locals as usize, self.max_stack as usize);
        let mut local_index = 0;

        // For non-static methods, local 0 is 'this'
        if !self.method.access_flags.contains(MethodAccessFlags::STATIC)
            && self.method_name != CLASS_INITIALIZER_NAME
        {
            if self.method_name == CONSTRUCTOR_NAME && self.current_class != "java/lang/Object" {
                frame.this_uninitialized = true;
                frame.set_local(local_index, VerificationType::UninitializedThis)?;
            } else {
                let this_type = VerificationType::Object(self.intern_name(self.current_class));
                frame.set_local(local_index, this_type)?;
            }
            local_index += 1;
        }

        for v_type in &self.parameters {
            if local_index >= self.max_locals {
                let message = "Arguments exceed max_locals".to_string();
                return Err(VerifyError::VerifyError(message));
            }

            if v_type.is_category2() {
                frame.set_local_category2(local_index, v_type.clone())?;
                local_index += 2;
            } else {
                frame.set_local(local_index, v_type.clone())?;
                local_index += 1;
            }
        }

        Ok(frame)
    }

    fn next_offset(&self, index: usize) -> u16 {
        if index + 1 < self.code_info.instruction_count() {
            self.code_info
                .offset_at(index + 1)
                .unwrap_or_else(|| self.code_info.code_length())
        } else {
            self.code_info.code_length()
        }
    }

    fn execute_instruction_body(
        &mut self,
        offset: u16,
        instruction: &Instruction,
        frame: &mut Frame,
    ) -> Result<()> {
        super::constraints::verify_state(
            self.class_file,
            self.code,
            &self.code_info,
            instruction,
            frame,
            self.context,
        )?;

        let handled = self.dispatch_standard_instruction(instruction, frame)?
            || self.handle_reference_instruction(offset, instruction, frame)?;

        handled
            .then_some(())
            .ok_or_else(|| VerifyError::VerifyError("Unhandled instruction".to_string()))
    }

    /// Executes an instruction, returning the next frame and successors.
    fn execute_instruction(
        &mut self,
        offset: u16,
        index: usize,
        instruction: &Instruction,
        mut frame: Frame,
    ) -> Result<(Frame, Vec<u16>, bool)> {
        self.execute_instruction_body(offset, instruction, &mut frame)?;
        let next_offset = self.next_offset(index);
        let (successors, falls_through) =
            compute_successors(offset, instruction, next_offset, &self.code_info)?;
        Ok((frame, successors, falls_through))
    }

    fn dispatch_standard_instruction(
        &self,
        instruction: &Instruction,
        frame: &mut Frame,
    ) -> Result<bool> {
        if handlers::load_store::dispatch_load_store(instruction, frame, self.context)? {
            return Ok(true);
        }
        if handlers::stack::dispatch_stack(instruction, frame)? {
            return Ok(true);
        }
        if handlers::math::dispatch_math(instruction, frame)? {
            return Ok(true);
        }
        if handlers::conversion::dispatch_conversion(instruction, frame)? {
            return Ok(true);
        }
        if handlers::comparison::dispatch_comparison(instruction, frame)? {
            return Ok(true);
        }
        if handlers::control::dispatch_control_vtype(
            instruction,
            frame,
            self.return_type.as_ref(),
            self.major_version,
            self.context,
        )? {
            return Ok(true);
        }
        if handlers::exceptions::dispatch_exceptions(instruction, frame, self.context)? {
            return Ok(true);
        }
        if handlers::misc::dispatch_misc(instruction, frame, self.class_file)? {
            return Ok(true);
        }
        Ok(false)
    }

    /// Handles reference-related instructions using zero-alloc borrowed constant pool lookups
    /// and the per-class `ClassName` interning cache.
    #[expect(
        clippy::too_many_lines,
        reason = "complete JVM reference instruction dispatch table"
    )]
    fn handle_reference_instruction(
        &mut self,
        offset: u16,
        instruction: &Instruction,
        frame: &mut Frame,
    ) -> Result<bool> {
        let resolver = ConstantPoolResolver::new(self.class_file);
        let name_cache = &mut self.name_cache;
        let mut intern = |name: &'a JavaStr| ClassName::intern_or_static(name_cache, name);

        match instruction {
            Instruction::New(index) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_new(frame, offset, class_name)?;
            }
            Instruction::Newarray(atype) => {
                handlers::references::handle_newarray(frame, atype)?;
            }
            Instruction::Anewarray(index) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_anewarray_with(frame, class_name, &mut intern)?;
            }
            Instruction::Multianewarray(index, dimensions) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_multianewarray_with(
                    frame,
                    class_name,
                    *dimensions,
                    &mut intern,
                )?;
            }
            Instruction::Getfield(index) => {
                let (class_name, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                handlers::references::handle_getfield_with(
                    frame,
                    class_name,
                    descriptor,
                    self.context,
                    &mut intern,
                )?;
            }
            Instruction::Putfield(index) => {
                let (class_name, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                handlers::references::handle_putfield(frame, class_name, descriptor, self.context)?;
            }
            Instruction::Getstatic(index) => {
                let (_, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                handlers::references::handle_getstatic_with(frame, descriptor, &mut intern)?;
            }
            Instruction::Putstatic(index) => {
                let (_, _, descriptor) = resolver.resolve_field_ref_borrowed(*index)?;
                handlers::references::handle_putstatic(frame, descriptor, self.context)?;
            }
            Instruction::Invokevirtual(index) | Instruction::Invokeinterface(index, _) => {
                let (class_name, method_name, descriptor) =
                    resolver.resolve_method_ref_borrowed(*index)?;
                handlers::references::handle_invoke_with(
                    frame,
                    class_name,
                    method_name,
                    descriptor,
                    false,
                    self.context,
                    &mut intern,
                )?;
            }
            Instruction::Invokespecial(index) => {
                let (class_name, method_name, descriptor) =
                    resolver.resolve_method_ref_borrowed(*index)?;
                handlers::references::handle_invokespecial_with(
                    frame,
                    class_name,
                    method_name,
                    descriptor,
                    self.current_class,
                    self.context,
                    &mut intern,
                )?;
            }
            Instruction::Invokestatic(index) => {
                let (class_name, method_name, descriptor) =
                    resolver.resolve_method_ref_borrowed(*index)?;
                handlers::references::handle_invoke_with(
                    frame,
                    class_name,
                    method_name,
                    descriptor,
                    true,
                    self.context,
                    &mut intern,
                )?;
            }
            Instruction::Invokedynamic(index) => {
                let descriptor = resolver.resolve_invoke_dynamic_borrowed(*index)?;
                handlers::references::handle_invokedynamic_with(
                    frame,
                    descriptor,
                    self.context,
                    &mut intern,
                )?;
            }
            Instruction::Checkcast(index) => {
                let class_name = resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_checkcast_with(frame, class_name, &mut intern)?;
            }
            Instruction::Instanceof(index) => {
                resolver.resolve_class_borrowed(*index)?;
                handlers::references::handle_instanceof(frame)?;
            }
            Instruction::Arraylength => {
                handlers::references::handle_arraylength(frame)?;
            }
            _ => return Ok(false),
        }

        Ok(true)
    }

    /// Processes exception handlers for the given instruction without cloning the frame or
    /// re-merging unchanged locals within a basic block.
    #[expect(clippy::too_many_arguments)]
    fn process_exception_handlers_fast(
        &mut self,
        offset: u16,
        instruction: &Instruction,
        current_frame: &Frame,
        handlers: &mut [ResolvedHandler],
        locals_gen: u32,
        last_merged_gen: &mut [u32],
        entries: &mut [Option<Frame>],
        worklist: &mut Worklist,
    ) -> Result<()> {
        let is_invokespecial = matches!(instruction, Instruction::Invokespecial(_));
        let mut invalidated_checked = false;
        let mut invalidated_local: Option<&VerificationType> = None;

        for (h_idx, handler) in handlers.iter_mut().enumerate() {
            if !handler.range_pc.contains(&offset) {
                continue;
            }
            if !is_invokespecial && last_merged_gen.get(h_idx).copied().unwrap_or(0) == locals_gen {
                continue;
            }

            if is_invokespecial && !invalidated_checked {
                invalidated_local = super::constraints::constructor_receiver_to_invalidate(
                    self.class_file,
                    instruction,
                    current_frame,
                )?;
                invalidated_checked = true;
            }

            if handler.exception_type.is_none() {
                let exception_type = if handler.catch_type == 0 {
                    VerificationType::java_lang_throwable()
                } else {
                    let class_name = self
                        .class_file
                        .constant_pool
                        .try_get_class(handler.catch_type)
                        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                    VerificationType::Object(ClassName::intern_or_static(
                        &mut self.name_cache,
                        class_name,
                    ))
                };
                if !exception_type
                    .is_assignable_to(&VerificationType::java_lang_throwable(), self.context)?
                {
                    return Err(VerifyError::VerifyError(
                        "Exception handler catch type must extend Throwable".to_string(),
                    ));
                }
                handler.exception_type = Some(exception_type);
            }

            let Some(exception_type) = handler.exception_type.as_ref() else {
                continue;
            };
            let handler_idx = handler.handler_idx.ok_or_else(|| {
                VerifyError::InvalidInstructionOffset(u32::from(handler.handler_pc))
            })?;
            let handler_slot = handler.handler_slot.ok_or_else(|| {
                VerifyError::InvalidInstructionOffset(u32::from(handler.handler_pc))
            })?;
            let entry = entries
                .get_mut(handler_slot)
                .ok_or_else(|| VerifyError::VerifyError("Missing target slot".to_string()))?;

            if let Some(existing) = entry.as_mut() {
                if existing.merge_exception_from(
                    current_frame,
                    exception_type,
                    invalidated_local,
                    self.context,
                )? {
                    worklist.add(handler_idx);
                }
            } else {
                *entry = Some(Frame::from_exception_source(
                    current_frame,
                    usize::from(self.max_stack),
                    exception_type.clone(),
                    invalidated_local,
                )?);
                worklist.add(handler_idx);
            }

            if !is_invokespecial && let Some(slot_gen) = last_merged_gen.get_mut(h_idx) {
                *slot_gen = locals_gen;
            }
        }

        Ok(())
    }

    /// Returns the verification trace.
    #[must_use]
    pub fn trace(&self) -> &VerificationTrace {
        &self.trace
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Version;
    use crate::attributes::{ArrayType, TableSwitch};
    use crate::constant::Constant;
    use crate::constant_pool::ConstantPool;
    use crate::verifiers::bytecode::handlers::test_utils::MockContext;

    type TestInferenceVerifier<'a> = InferenceVerifier<'a, 'a, MockContext>;

    fn create_mock_class_file() -> ClassFile<'static> {
        let mut constant_pool = ConstantPool::default();
        constant_pool.add(Constant::utf8("TestClass")).unwrap();
        let this_class_index = constant_pool.add(Constant::Class(1)).unwrap();
        constant_pool.add(Constant::utf8("testMethod")).unwrap();
        constant_pool.add(Constant::utf8("()V")).unwrap();
        constant_pool.add(Constant::utf8("Code")).unwrap();

        ClassFile {
            version: Version::Java5 { minor: 0 }, // Pre-Java 6 for inference testing
            constant_pool,
            access_flags: crate::ClassAccessFlags::PUBLIC,
            this_class: this_class_index,
            super_class: 0,
            interfaces: vec![],
            fields: vec![],
            methods: vec![],
            attributes: vec![],
            code_source_url: None,
        }
    }

    struct ReferenceClassFile {
        class_file: ClassFile<'static>,
        class_index: u16,
        array_class_index: u16,
        field_index: u16,
        long_field_index: u16,
        init_index: u16,
        virtual_index: u16,
        static_index: u16,
        interface_index: u16,
        dynamic_index: u16,
    }

    fn create_reference_class_file() -> ReferenceClassFile {
        let mut class_file = create_mock_class_file();
        let class_index = class_file.this_class;
        let array_class_index = class_file.constant_pool.add_class("[[LTestClass;").unwrap();
        let field_index = class_file
            .constant_pool
            .add_field_ref(class_index, "value", "I")
            .unwrap();
        let long_field_index = class_file
            .constant_pool
            .add_field_ref(class_index, "wide", "J")
            .unwrap();
        let init_index = class_file
            .constant_pool
            .add_method_ref(class_index, CONSTRUCTOR_NAME, "()V")
            .unwrap();
        let virtual_index = class_file
            .constant_pool
            .add_method_ref(class_index, "virtualMethod", "()I")
            .unwrap();
        let static_index = class_file
            .constant_pool
            .add_method_ref(class_index, "staticMethod", "()I")
            .unwrap();
        let interface_index = class_file
            .constant_pool
            .add_interface_method_ref(class_index, "interfaceMethod", "()I")
            .unwrap();
        let dynamic_index = class_file
            .constant_pool
            .add_invoke_dynamic(0, "dynamicMethod", "()I")
            .unwrap();

        ReferenceClassFile {
            class_file,
            class_index,
            array_class_index,
            field_index,
            long_field_index,
            init_index,
            virtual_index,
            static_index,
            interface_index,
            dynamic_index,
        }
    }

    fn method_with(
        access_flags: MethodAccessFlags,
        descriptor_index: u16,
        code: Vec<Instruction>,
        max_stack: u16,
        max_locals: u16,
        exception_table: Vec<ExceptionTableEntry>,
    ) -> Method {
        Method {
            access_flags,
            name_index: 3,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: 5,
                max_stack,
                max_locals,
                code,
                exception_table,
                attributes: Vec::new(),
            }],
        }
    }

    fn static_method(code: Vec<Instruction>, max_stack: u16, max_locals: u16) -> Method {
        method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            code,
            max_stack,
            max_locals,
            Vec::new(),
        )
    }

    fn inference_verifier<'a>(
        class_file: &'a ClassFile<'static>,
        method: &'a Method,
        context: &'a MockContext,
        config: &'a VerifierConfig,
    ) -> TestInferenceVerifier<'a> {
        TestInferenceVerifier::new(class_file, method, context, config).unwrap()
    }

    #[test]
    fn straight_line_stack_map_does_not_allocate_a_frame_table() {
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut code = Vec::new();
        for index in 0..512 {
            code.extend([Instruction::Iconst_0, Instruction::Istore_w(index)]);
        }
        code.extend([
            Instruction::Iload_w(511),
            Instruction::Pop,
            Instruction::Return,
        ]);
        let method = static_method(code, 1, 512);
        let mut verifier = inference_verifier(&class, &method, &context, &config);

        FRAME_TABLE_BUILDS.set(0);
        assert!(verifier.infer_stack_map_frames().unwrap().is_none());
        assert_eq!(FRAME_TABLE_BUILDS.get(), 0);
    }

    #[test]
    fn sparse_locals_only_retain_liveness_at_block_entries() {
        use Instruction::{Goto, Iconst_1, Iload_0, Iload_w, Istore_0, Istore_w, Nop, Pop, Return};

        // Only slot zero crosses the jump. A high scratch slot at the end must not
        // require a full set of live bits at every instruction in the long block.
        let mut code = vec![Iconst_1, Istore_0, Goto(3)];
        code.extend(std::iter::repeat_n(Nop, 4096));
        code.extend([Iload_0, Istore_w(16383), Iload_w(16383), Pop, Return]);
        let method = static_method(code, 1, 16384);
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let mut verifier = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);
        let initial = verifier.create_initial_frame().unwrap();
        let targets = verifier.collect_targets(true).unwrap();
        let inferred = verifier.infer_frames(initial.clone(), &targets).unwrap();
        let (bits, words) = verifier
            .compute_local_liveness(&initial, &targets, &inferred.entries, 0)
            .unwrap();
        assert_eq!(bits.len(), targets.entries_len() * words);
        let (_, frames) = verifier.infer_stack_map_frames_pruned().unwrap().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1.locals[0], VerificationType::Integer);
        assert!(frames[0].1.locals[1..].iter().all(VerificationType::is_top));
    }

    #[test]
    fn pruned_stack_maps_visit_backward_jump_chain_linearly() {
        use Instruction::{Goto, Iconst_0, Iload_0, Istore_0, Pop, Return};

        // Jump to the last goto, then walk backwards to the only read of slot 0.
        // A repeated reverse scan moves liveness across just one goto per pass.
        const JUMPS: i16 = 512;
        let mut code = vec![
            Iconst_0,
            Istore_0,
            Goto(3 * (JUMPS + 1)),
            Iload_0,
            Pop,
            Return,
        ];
        code.extend(std::iter::repeat_n(
            Goto(-3),
            usize::try_from(JUMPS).unwrap(),
        ));
        let len = code.len();
        let class = create_mock_class_file();
        let method = static_method(code, 1, 1);
        let config = VerifierConfig::default();
        let mut verifier = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);

        LIVENESS_VISITS.set(0);
        let (_, frames) = verifier.infer_stack_map_frames_pruned().unwrap().unwrap();
        assert_eq!(frames.len(), usize::try_from(JUMPS).unwrap() + 1);
        assert!(
            frames
                .iter()
                .all(|(_, frame)| frame.locals == [VerificationType::Integer])
        );
        let visits = LIVENESS_VISITS.get();
        assert!(
            visits <= 6 * len,
            "{visits} liveness visits for {len} instructions"
        );
    }

    #[test]
    fn pruned_stack_maps_propagate_handler_reads_to_protected_code() {
        use Instruction::{Aconst_null, Athrow, Goto, Iconst_0, Iload_0, Istore_0, Pop, Return};

        // The only read of slot 0 is in the first handler. Both throws occur
        // later in the bytecode and have already been visited in reverse order.
        let class = create_mock_class_file();
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![
                Iconst_0,
                Istore_0,
                Goto(9),
                Pop,
                Iload_0,
                Pop,
                Return,
                Instruction::Nop,
                Athrow,
                Aconst_null,
                Athrow,
            ],
            1,
            1,
            vec![
                ExceptionTableEntry {
                    range_pc: 10..11,
                    handler_pc: 5,
                    catch_type: 0,
                },
                ExceptionTableEntry {
                    range_pc: 11..13,
                    handler_pc: 9,
                    catch_type: 0,
                },
            ],
        );
        let config = VerifierConfig::default();
        let mut verifier = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);
        let (_, frames) = verifier.infer_stack_map_frames_pruned().unwrap().unwrap();
        assert_eq!(frames.len(), 3);
        assert!(
            frames
                .iter()
                .all(|(_, frame)| frame.locals == [VerificationType::Integer])
        );
    }

    #[test]
    fn switch_arms_merge_before_the_common_tail_runs() {
        use Instruction::{Aconst_null, Aload_0, Goto, Iconst_0, Nop, Pop, Return, Tableswitch};

        let mut class = create_mock_class_file();
        let descriptor = class
            .constant_pool
            .add_utf8("(Ljava/lang/Object;)V")
            .unwrap();
        // Each arm contributes a different type to the same Pop. Once popped,
        // the rest of the method has exactly the same state on both paths.
        let mut code = vec![
            Iconst_0,
            Tableswitch(Box::new(TableSwitch {
                default: 23,
                low: 0,
                high: 1,
                offsets: vec![23, 27],
            })),
            Aload_0,
            Goto(7),
            Aconst_null,
            Goto(3),
            Pop,
        ];
        code.extend(std::iter::repeat_n(Nop, 128));
        code.push(Return);
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            descriptor,
            code,
            1,
            1,
            vec![],
        );
        // A single pass suffices for this acyclic graph. Keep the budget small
        // to expose the same regression as a switch with thousands of arms.
        let config = VerifierConfig::default().with_max_inference_iterations(1);
        inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config)
            .verify()
            .unwrap();
    }

    #[test]
    fn dense_branch_targets_keep_absolute_instruction_indices() {
        let class = create_mock_class_file();
        let mut code = vec![Instruction::Goto(3); 21_000];
        code.push(Instruction::Return);
        let method = static_method(code, 0, 0);
        let config = VerifierConfig::default();
        let mut verifier = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);
        let initial = verifier.create_initial_frame().unwrap();
        let targets = verifier.control_flow_targets().unwrap();
        let state = verifier.infer_frames(initial, &targets).unwrap();
        assert_eq!(state.iterations, 21_001);
        assert!(
            targets
                .entry_slot(21_000)
                .and_then(|s| state.entries.get(s))
                .is_some_and(Option::is_some)
        );
        assert!(state.reached.iter().all(|&visited| visited));
    }

    #[test]
    fn long_blocks_retain_only_entry_and_target_frames() {
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        for with_handler in [false, true] {
            let mut code = vec![Instruction::Nop; 1_000];
            let mut handlers = Vec::new();
            if with_handler {
                code.extend([Instruction::Return, Instruction::Pop, Instruction::Return]);
                handlers.push(ExceptionTableEntry {
                    range_pc: 0..1_000,
                    handler_pc: 1_001,
                    catch_type: 0,
                });
            } else {
                code.extend([Instruction::Goto(3), Instruction::Return]);
            }
            let method = method_with(
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                4,
                code,
                1,
                256,
                handlers,
            );
            let mut verifier = inference_verifier(&class, &method, &context, &config);
            let initial = verifier.create_initial_frame().unwrap();
            let targets = verifier.control_flow_targets().unwrap();
            let mut state = verifier.infer_frames(initial, &targets).unwrap();
            assert_eq!(state.entries.len(), 2);
            assert!(state.reached.iter().all(|&reached| reached));
            // A block cannot be resumed from an interior instruction.
            let error = verifier.infer_block(500, &targets, &mut state).unwrap_err();
            assert_eq!(error, VerifyError::VerifyError("Missing frame".to_string()));
        }
    }

    #[test]
    fn rejects_empty_code_and_inconsistent_branch_boundaries() {
        let class = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let empty = static_method(vec![], 0, 0);
        let mut verifier = inference_verifier(&class, &empty, &context, &config);
        assert!(verifier.infer_stack_map_frames().is_err());

        // A precomputed offset table must still contain every explicit target.
        let method = static_method(vec![Instruction::Goto(3), Instruction::Return], 0, 0);
        let mut verifier = InferenceVerifier::with_code_info(
            &class,
            &method,
            &context,
            &config,
            Some(CodeInfo::new(vec![0, 4], 5)),
        )
        .unwrap();
        assert_eq!(
            verifier.verify().unwrap_err(),
            VerifyError::InvalidInstructionOffset(3)
        );
        assert_eq!(
            verifier.infer_stack_map_frames().unwrap_err(),
            VerifyError::InvalidInstructionOffset(3)
        );

        // A trailing conditional branch must report falling off the end before merging its target.
        let trailing_branch = static_method(
            vec![
                Instruction::Iconst_0,
                Instruction::Dup,
                Instruction::Ifeq(-2),
            ],
            2,
            0,
        );
        let error = inference_verifier(&class, &trailing_branch, &context, &config)
            .verify()
            .unwrap_err();
        assert!(error.to_string().contains("falls off the end"), "{error}");
    }

    #[test]
    fn test_inference_simple_method() {
        let class_file = create_mock_class_file();
        let code = vec![Instruction::Return];
        let code_attribute = Attribute::Code {
            name_index: 5,
            max_stack: 1,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![code_attribute],
        };

        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let mut verifier =
            TestInferenceVerifier::new(&class_file, &method, &context, &config).unwrap();
        let result = verifier.verify();

        assert!(result.is_ok());
    }

    #[test]
    fn test_debug_trace_context_and_no_code_error() {
        let class_file = create_mock_class_file();
        let method = static_method(vec![Instruction::Return], 0, 0);
        let config = VerifierConfig::default().with_trace(true);
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        assert!(format!("{verifier:?}").contains("InferenceVerifier"));
        assert!(verifier.trace().is_enabled());
        assert!(verifier.verify().is_ok());
        assert!(
            context
                .is_subclass(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
                .unwrap()
        );
        assert!(
            context
                .is_assignable(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
                .unwrap()
        );
        assert_eq!(
            "java/lang/Object",
            context
                .common_superclass(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
                .unwrap()
        );

        let missing_code = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: Vec::new(),
        };
        assert!(TestInferenceVerifier::new(&class_file, &missing_code, &context, &config).is_err());

        let non_code_attr = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![Attribute::Deprecated { name_index: 5 }],
        };
        assert!(
            TestInferenceVerifier::new(&class_file, &non_code_attr, &context, &config).is_err()
        );
    }

    #[test]
    fn test_inference_rejects_invalid_class_method_metadata() {
        let mut class_file = create_mock_class_file();
        let invalid_descriptor = class_file.constant_pool.add_utf8("invalid").unwrap();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let bad_code = static_method(vec![Instruction::Goto(i16::MAX)], 0, 0);
        assert!(TestInferenceVerifier::new(&class_file, &bad_code, &context, &config).is_err());

        let method = static_method(vec![Instruction::Return], 0, 0);
        let mut bad_class_file = class_file.clone();
        bad_class_file.this_class = 999;
        assert!(TestInferenceVerifier::new(&bad_class_file, &method, &context, &config).is_err());

        let mut bad_name = method.clone();
        bad_name.name_index = 999;
        assert!(TestInferenceVerifier::new(&class_file, &bad_name, &context, &config).is_err());

        let mut bad_descriptor_index = method;
        bad_descriptor_index.descriptor_index = 999;
        assert!(
            TestInferenceVerifier::new(&class_file, &bad_descriptor_index, &context, &config)
                .is_err()
        );

        let bad_descriptor_text = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            invalid_descriptor,
            vec![Instruction::Return],
            0,
            0,
            Vec::new(),
        );
        assert!(
            TestInferenceVerifier::new(&class_file, &bad_descriptor_text, &context, &config)
                .is_err()
        );
    }

    #[test]
    fn test_inference_exception_handler_rejects_missing_catch_type() {
        let class_file = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let invalid_catch = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Nop],
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 0,
                catch_type: 999,
            }],
        );
        let mut invalid_catch_verifier =
            inference_verifier(&class_file, &invalid_catch, &context, &config);
        let targets = invalid_catch_verifier.control_flow_targets().unwrap();
        let mut handlers = invalid_catch_verifier.build_resolved_handlers(&targets);
        let mut last_gen = vec![0u32; handlers.len()];
        let mut entries = vec![None; targets.entries_len()];
        let mut worklist = Worklist::new(1);
        assert!(
            invalid_catch_verifier
                .process_exception_handlers_fast(
                    0,
                    &Instruction::Nop,
                    &Frame::new(1, 1),
                    &mut handlers,
                    1,
                    &mut last_gen,
                    &mut entries,
                    &mut worklist,
                )
                .is_err()
        );
    }

    #[test]
    fn test_constructor_and_parameter_initial_frames() {
        let mut class_file = create_mock_class_file();
        let init_name = class_file.constant_pool.add_utf8(CONSTRUCTOR_NAME).unwrap();
        let descriptor = class_file
            .constant_pool
            .add_utf8("(JDLTestClass;)V")
            .unwrap();
        let method = method_with(
            MethodAccessFlags::PUBLIC,
            descriptor,
            vec![Instruction::Return],
            0,
            7,
            Vec::new(),
        );
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let mut constructor = method;
        constructor.name_index = init_name;
        let mut verifier = inference_verifier(&class_file, &constructor, &context, &config);
        let frame = verifier.create_initial_frame().unwrap();
        assert_eq!(frame.locals[0], VerificationType::UninitializedThis);
        assert_eq!(frame.locals[1], VerificationType::Long);
        assert_eq!(frame.locals[2], VerificationType::Top);
        assert_eq!(frame.locals[3], VerificationType::Double);
        assert_eq!(frame.locals[4], VerificationType::Top);
        assert_eq!(frame.locals[5], VerificationType::object("TestClass"));

        let small = method_with(
            MethodAccessFlags::PUBLIC,
            descriptor,
            vec![Instruction::Return],
            0,
            2,
            Vec::new(),
        );
        let mut small_verifier = inference_verifier(&class_file, &small, &context, &config);
        assert!(small_verifier.create_initial_frame().is_err());

        let int_descriptor = class_file.constant_pool.add_utf8("(I)V").unwrap();
        let no_local_slot = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            int_descriptor,
            vec![Instruction::Return],
            0,
            0,
            Vec::new(),
        );
        let mut no_local_slot_verifier =
            inference_verifier(&class_file, &no_local_slot, &context, &config);
        let error = no_local_slot_verifier.create_initial_frame().unwrap_err();
        assert_eq!(no_local_slot_verifier.verify().unwrap_err(), error);
        assert_eq!(
            no_local_slot_verifier.infer_stack_map_frames().unwrap_err(),
            error
        );
    }

    #[test]
    fn test_reference_instruction_dispatch() {
        let ReferenceClassFile {
            class_file,
            class_index,
            array_class_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        assert!(
            verifier
                .handle_reference_instruction(0, &Instruction::New(class_index), &mut frame)
                .unwrap()
        );
        assert_eq!(frame.pop().unwrap(), VerificationType::Uninitialized(0));

        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Newarray(ArrayType::Int), &mut frame)
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));

        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Anewarray(class_index), &mut frame)
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));

        frame.push(VerificationType::Integer).unwrap();
        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(
                0,
                &Instruction::Multianewarray(array_class_index, 2),
                &mut frame,
            )
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));
    }

    #[test]
    fn test_reference_instruction_dispatch_field_access() {
        let ReferenceClassFile {
            class_file,
            field_index,
            long_field_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Getfield(field_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame.push(VerificationType::Null).unwrap();
        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Putfield(field_index), &mut frame)
            .unwrap();

        verifier
            .handle_reference_instruction(0, &Instruction::Getstatic(long_field_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop_category2().unwrap(), VerificationType::Long);

        frame.push(VerificationType::Integer).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Putstatic(field_index), &mut frame)
            .unwrap();
    }

    #[test]
    fn test_reference_instruction_dispatch_invoke() {
        let ReferenceClassFile {
            class_file,
            init_index,
            virtual_index,
            static_index,
            interface_index,
            dynamic_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Invokevirtual(virtual_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        verifier
            .handle_reference_instruction(0, &Instruction::Invokestatic(static_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(
                0,
                &Instruction::Invokeinterface(interface_index, 1),
                &mut frame,
            )
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame.push(VerificationType::Uninitialized(0)).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Invokespecial(init_index), &mut frame)
            .unwrap();

        verifier
            .handle_reference_instruction(0, &Instruction::Invokedynamic(dynamic_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);
    }

    #[test]
    fn test_reference_instruction_dispatch_type_ops() {
        let ReferenceClassFile {
            class_file,
            class_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        let mut frame = Frame::new(4, 8);
        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Checkcast(class_index), &mut frame)
            .unwrap();
        assert!(matches!(frame.pop().unwrap(), VerificationType::Object(_)));

        frame.push(VerificationType::Null).unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Instanceof(class_index), &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        frame
            .push(VerificationType::primitive_array(VerificationType::Integer))
            .unwrap();
        verifier
            .handle_reference_instruction(0, &Instruction::Arraylength, &mut frame)
            .unwrap();
        assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

        assert!(
            !verifier
                .handle_reference_instruction(0, &Instruction::Return, &mut frame)
                .unwrap()
        );
    }

    #[test]
    fn test_execute_instruction_dispatch_and_errors() {
        let ReferenceClassFile {
            class_file,
            class_index,
            ..
        } = create_reference_class_file();
        let method = static_method(vec![Instruction::Nop, Instruction::Return], 8, 4);
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Nop, Frame::new(4, 8))
                .is_ok()
        );

        let mut load = Frame::new(4, 8);
        load.locals[0] = VerificationType::Integer;
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Iload_0, load)
                .is_ok()
        );

        let mut stack = Frame::new(4, 8);
        stack.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Pop, stack)
                .is_ok()
        );

        let mut math = Frame::new(4, 8);
        math.push(VerificationType::Integer).unwrap();
        math.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Iadd, math)
                .is_ok()
        );

        let mut conversion = Frame::new(4, 8);
        conversion.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::I2l, conversion)
                .is_ok()
        );

        let mut comparison = Frame::new(4, 8);
        comparison.push_category2(VerificationType::Long).unwrap();
        comparison.push_category2(VerificationType::Long).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Lcmp, comparison)
                .is_ok()
        );

        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Return, Frame::new(4, 8))
                .is_ok()
        );
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Ireturn, Frame::new(4, 8))
                .is_err()
        );

        let mut throwing = Frame::new(4, 8);
        throwing
            .push(VerificationType::java_lang_throwable())
            .unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Athrow, throwing)
                .is_ok()
        );

        let mut reference = Frame::new(4, 8);
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::New(class_index), reference.clone())
                .is_ok()
        );
        reference.push(VerificationType::Integer).unwrap();
        assert!(
            verifier
                .execute_instruction(0, 0, &Instruction::Impdep1, reference)
                .is_err()
        );
    }

    #[test]
    fn test_exception_handlers_typed_catch_merge() {
        let mut class_file = create_mock_class_file();
        let catch_index = class_file
            .constant_pool
            .add_class("java/lang/Exception")
            .unwrap();
        let code = vec![Instruction::Nop, Instruction::Return];
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            code,
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 1,
                catch_type: catch_index,
            }],
        );
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);
        let targets = verifier.control_flow_targets().unwrap();
        let mut handlers = verifier.build_resolved_handlers(&targets);
        let mut last_gen = vec![0u32; handlers.len()];
        let mut entries = vec![None; targets.entries_len()];
        let mut worklist = Worklist::new(2);
        let mut current = Frame::new(1, 1);
        current.locals[0] = VerificationType::object("java/lang/String");
        let mut existing = Frame::new(1, 1);
        existing.locals[0] = VerificationType::object("java/lang/Integer");
        existing
            .push(VerificationType::object("java/lang/Exception"))
            .unwrap();
        entries[targets.entry_slot(1).unwrap()] = Some(existing);
        verifier
            .process_exception_handlers_fast(
                0,
                &Instruction::Nop,
                &current,
                &mut handlers,
                1,
                &mut last_gen,
                &mut entries,
                &mut worklist,
            )
            .unwrap();
        assert!(!worklist.is_empty());
    }

    #[test]
    fn test_exception_handler_validates_invokespecial() {
        let mut class_file = create_mock_class_file();
        let ordinary_method = class_file
            .constant_pool
            .add_method_ref(class_file.this_class, "ordinary", "()V")
            .unwrap();
        let context = MockContext::PERMISSIVE;
        let config = VerifierConfig::default();
        for (index, valid) in [(0, false), (ordinary_method, true)] {
            let method = method_with(
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                4,
                vec![Instruction::Invokespecial(index), Instruction::Return],
                1,
                1,
                vec![ExceptionTableEntry {
                    range_pc: 0..3,
                    handler_pc: 3,
                    catch_type: 0,
                }],
            );
            let mut verifier = inference_verifier(&class_file, &method, &context, &config);
            let targets = verifier.control_flow_targets().unwrap();
            let mut handlers = verifier.build_resolved_handlers(&targets);
            let mut last_gen = vec![0u32; handlers.len()];
            let mut entries = vec![None; targets.entries_len()];
            let mut current = Frame::new(1, 1);
            current.locals = vec![VerificationType::Integer];
            let mut worklist = Worklist::new(2);
            let result = verifier.process_exception_handlers_fast(
                0,
                &Instruction::Invokespecial(index),
                &current,
                &mut handlers,
                1,
                &mut last_gen,
                &mut entries,
                &mut worklist,
            );
            let slot = targets.entry_slot(1).unwrap();
            if valid {
                result.unwrap();
                assert_eq!(entries[slot].as_ref().unwrap().locals, current.locals);
                assert!(!worklist.is_empty());
            } else {
                assert!(result.is_err());
                assert!(entries[slot].is_none());
                assert!(worklist.is_empty());
            }
        }
    }

    #[test]
    fn test_exception_handlers_catch_all() {
        let class_file = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let catch_all = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Nop, Instruction::Return],
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 1,
                catch_type: 0,
            }],
        );
        let mut catch_all_verifier = inference_verifier(&class_file, &catch_all, &context, &config);
        let targets = catch_all_verifier.control_flow_targets().unwrap();
        let mut handlers = catch_all_verifier.build_resolved_handlers(&targets);
        let mut last_gen = vec![0u32; handlers.len()];
        let mut catch_all_entries = vec![None; targets.entries_len()];
        let mut catch_all_worklist = Worklist::new(2);
        catch_all_verifier
            .process_exception_handlers_fast(
                0,
                &Instruction::Nop,
                &Frame::new(1, 1),
                &mut handlers,
                1,
                &mut last_gen,
                &mut catch_all_entries,
                &mut catch_all_worklist,
            )
            .unwrap();
        assert!(catch_all_entries[targets.entry_slot(1).unwrap()].is_some());

        let mut no_match_entries = vec![None; targets.entries_len()];
        let mut no_match_worklist = Worklist::new(2);
        let mut no_match_gen = vec![0u32; handlers.len()];
        catch_all_verifier
            .process_exception_handlers_fast(
                1,
                &Instruction::Return,
                &Frame::new(1, 1),
                &mut handlers,
                1,
                &mut no_match_gen,
                &mut no_match_entries,
                &mut no_match_worklist,
            )
            .unwrap();
        assert!(no_match_worklist.is_empty());
    }

    #[test]
    fn test_exception_handlers_invalid_handler_pc() {
        let class_file = create_mock_class_file();
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let invalid_handler = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Nop, Instruction::Return],
            1,
            1,
            vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 99,
                catch_type: 0,
            }],
        );
        let mut invalid_handler_verifier =
            inference_verifier(&class_file, &invalid_handler, &context, &config);
        let targets = ControlFlowTargets::new();
        let mut handlers = invalid_handler_verifier.build_resolved_handlers(&targets);
        let mut last_gen = vec![0u32; handlers.len()];
        let mut invalid_entries = vec![None; targets.entries_len()];
        let mut invalid_worklist = Worklist::new(2);
        assert!(
            invalid_handler_verifier
                .process_exception_handlers_fast(
                    0,
                    &Instruction::Nop,
                    &Frame::new(1, 1),
                    &mut handlers,
                    1,
                    &mut last_gen,
                    &mut invalid_entries,
                    &mut invalid_worklist,
                )
                .is_err()
        );

        let low_iteration_config = VerifierConfig::default().with_max_inference_iterations(0);
        let low_iteration_method = static_method(vec![Instruction::Return], 0, 0);
        let mut low_iteration = inference_verifier(
            &class_file,
            &low_iteration_method,
            &context,
            &low_iteration_config,
        );
        assert!(low_iteration.verify().is_err());
    }

    #[test]
    fn test_inference_requeues_changed_merge_point() {
        let mut class_file = create_mock_class_file();
        let class_a = class_file.constant_pool.add_class("A").unwrap();
        let class_b = class_file.constant_pool.add_class("B").unwrap();
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![
                Instruction::Iconst_0,
                Instruction::Ifeq(10),
                Instruction::Aconst_null,
                Instruction::Checkcast(class_a),
                Instruction::Goto(7),
                Instruction::Aconst_null,
                Instruction::Checkcast(class_b),
                Instruction::Pop,
                Instruction::Return,
            ],
            1,
            0,
            Vec::new(),
        );
        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;
        let mut verifier = inference_verifier(&class_file, &method, &context, &config);

        assert!(verifier.verify().is_ok());
    }

    #[test]
    fn test_inference_with_loop() {
        let class_file = create_mock_class_file();
        // Simple loop: iconst_0, istore_0, iload_0, iconst_1, iadd, istore_0, goto 2
        let code = vec![
            Instruction::Iconst_0, // 0
            Instruction::Istore_0, // 1
            Instruction::Iload_0,  // 2; loop target
            Instruction::Iconst_1, // 3
            Instruction::Iadd,     // 4
            Instruction::Pop,      // 5
            Instruction::Return,   // 6
        ];
        let code_attribute = Attribute::Code {
            name_index: 5,
            max_stack: 2,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![code_attribute],
        };

        let config = VerifierConfig::default();
        let context = MockContext::PERMISSIVE;

        let mut verifier =
            TestInferenceVerifier::new(&class_file, &method, &context, &config).unwrap();
        let result = verifier.verify();

        assert!(result.is_ok());
    }

    #[test]
    fn test_inference_max_iterations() {
        let class_file = create_mock_class_file();
        let code = vec![Instruction::Return];
        let code_attribute = Attribute::Code {
            name_index: 5,
            max_stack: 1,
            max_locals: 1,
            code,
            exception_table: vec![],
            attributes: vec![],
        };

        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: 3,
            descriptor_index: 4,
            attributes: vec![code_attribute],
        };

        let config = VerifierConfig::default().with_max_inference_iterations(1);
        let context = MockContext::PERMISSIVE;

        let mut verifier =
            TestInferenceVerifier::new(&class_file, &method, &context, &config).unwrap();
        let result = verifier.verify();

        // Should succeed with just one instruction
        assert!(result.is_ok());
    }

    #[test]
    fn unreachable_trailing_code_fails_before_liveness_for_both_pruning_modes() {
        use Instruction::{Goto, Iconst_0, Istore_0, Nop, Return};

        // Non-parameter local slot 0 is initialized before branching to Return,
        // followed by an unreachable trailing Nop that would fail fallthrough
        // if liveness ran before reachability validation.
        let class = create_mock_class_file();
        let method = static_method(vec![Iconst_0, Istore_0, Goto(3), Return, Nop], 1, 2);
        let config = VerifierConfig::default();

        let mut unpruned = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);
        let unpruned_err = unpruned.infer_stack_map_frames().unwrap_err();
        assert_eq!(unpruned_err, unreachable_code(6));

        LIVENESS_VISITS.set(0);
        let mut pruned = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);
        let pruned_err = pruned.infer_stack_map_frames_pruned().unwrap_err();
        assert_eq!(pruned_err, unpruned_err);
        assert_eq!(LIVENESS_VISITS.get(), 0);
    }

    #[test]
    fn pruned_liveness_handles_duplicate_branch_predecessors_from_same_block() {
        use Instruction::{
            Iconst_0, Iconst_1, Iload_0, Istore_0, Istore_1, Pop, Return, Tableswitch,
        };

        // Slot 0 is read at the shared switch target; slot 1 is dead. Multiple switch arms
        // from block 0 target the same block, exercising O(1) predecessor deduplication.
        let class = create_mock_class_file();
        let code = vec![
            Iconst_0, // 0
            Istore_0, // 1
            Iconst_1, // 2
            Istore_1, // 3
            Iconst_0, // 4
            // 5..28 (1 + 2 pad + 4*3 + 4*2 = 23 bytes): target offset 5 + 23 = 28
            Tableswitch(Box::new(TableSwitch {
                default: 23,
                low: 0,
                high: 1,
                offsets: vec![23, 23],
            })),
            Iload_0, // 28
            Pop,     // 29
            Return,  // 30
        ];
        let method = static_method(code, 2, 2);
        let config = VerifierConfig::default();
        let mut verifier = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &config);

        let (_, frames) = verifier.infer_stack_map_frames_pruned().unwrap().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, 28);
        assert_eq!(
            frames[0].1.locals,
            vec![VerificationType::Integer, VerificationType::Top]
        );
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_subroutine_verification_and_error_paths() {
        use super::super::config::VerifierFlags;

        let mut class = create_mock_class_file();
        class.version = Version::Java6 { minor: 0 };
        let throwable = class
            .constant_pool
            .add_class("java/lang/Throwable")
            .unwrap();
        let non_throwable = class.constant_pool.add_class("java/lang/String").unwrap();
        let allow_cfg = VerifierConfig {
            flags: VerifierFlags::ALLOW_JSR_RET,
            ..VerifierConfig::default()
        };

        // 1. Valid subroutine with Jsr, Jsr_w, Ret, Ret_w, branch merge inside subroutine, and exception handlers (catch 0 & Throwable)
        let code = vec![
            Instruction::Jsr(9),    // 0 (3) -> 9, ret = 3
            Instruction::Jsr_w(18), // 3 (5) -> 3+18=21, ret = 8
            Instruction::Return,    // 8 (1)
            // sub1 at 9:
            Instruction::Astore_1, // 9 (1)
            Instruction::Iconst_0, // 10 (1)
            Instruction::Ifeq(6),  // 11 (3) -> 17
            Instruction::Goto(3),  // 14 (3) -> 17
            Instruction::Nop,      // 17 (1)
            Instruction::Nop,      // 18 (1)
            Instruction::Ret(1),   // 19 (2) -> next 21
            // sub2 at 21:
            Instruction::Astore_w(2), // 21 (4)
            Instruction::Ret_w(2),    // 25 (4) -> next 29
            // handler at 29:
            Instruction::Pop,    // 29 (1)
            Instruction::Return, // 30 (1)
        ];
        let method = Method {
            access_flags: MethodAccessFlags::STATIC,
            name_index: class.constant_pool.add_utf8("subTest").unwrap(),
            descriptor_index: class.constant_pool.add_utf8("()V").unwrap(),
            attributes: vec![Attribute::Code {
                name_index: class.constant_pool.add_utf8("Code").unwrap(),
                max_stack: 4,
                max_locals: 4,
                code,
                exception_table: vec![
                    ExceptionTableEntry {
                        range_pc: 9..21,
                        handler_pc: 29,
                        catch_type: 0,
                    },
                    ExceptionTableEntry {
                        range_pc: 21..29,
                        handler_pc: 29,
                        catch_type: throwable,
                    },
                ],
                attributes: Vec::new(),
            }],
        };
        let mut verifier =
            inference_verifier(&class, &method, &MockContext::PERMISSIVE, &allow_cfg);
        assert!(verifier.verify().is_ok());

        // 2. Non-Throwable catch type in subroutine (lines 1395-1396)
        let bad_catch_method = Method {
            access_flags: MethodAccessFlags::STATIC,
            name_index: method.name_index,
            descriptor_index: method.descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: class.constant_pool.add_utf8("Code").unwrap(),
                max_stack: 4,
                max_locals: 4,
                code: vec![
                    Instruction::Jsr(4),
                    Instruction::Return,
                    Instruction::Astore_1,
                    Instruction::Ret(1),
                    Instruction::Pop,
                    Instruction::Return,
                ],
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 4..7,
                    handler_pc: 7,
                    catch_type: non_throwable,
                }],
                attributes: Vec::new(),
            }],
        };
        let mut v = inference_verifier(&class, &bad_catch_method, &MockContext::STRICT, &allow_cfg);
        assert!(v.verify().is_err());

        // 3. Subroutine iteration limit exceeded (lines 1357-1359)
        let tiny_cfg = VerifierConfig {
            flags: VerifierFlags::ALLOW_JSR_RET,
            max_inference_iterations: 0,
            ..VerifierConfig::default()
        };
        let mut v = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &tiny_cfg);
        assert!(v.verify().is_err());

        // 4. Jsr with uninitialized reference, recursive Jsr, Ret/Ret_w outside subroutine, invalid Ret/Ret_w local
        let this_cls = class.this_class;
        for bad_code in [
            vec![
                Instruction::New(this_cls),
                Instruction::Jsr(4),
                Instruction::Return,
                Instruction::Astore_1,
                Instruction::Ret(1),
            ],
            vec![Instruction::Jsr(0), Instruction::Return],
            vec![Instruction::Ret(0)],
            vec![Instruction::Ret_w(0)],
            vec![
                Instruction::Jsr(4),
                Instruction::Return,
                Instruction::Astore_1,
                Instruction::Ret(2),
            ],
            vec![
                Instruction::Jsr(4),
                Instruction::Return,
                Instruction::Astore_1,
                Instruction::Ret_w(2),
            ],
        ] {
            let m = static_method(bad_code, 4, 4);
            let mut v = inference_verifier(&class, &m, &MockContext::PERMISSIVE, &allow_cfg);
            assert!(v.verify().is_err());
        }

        // 5. Subroutines rejected on Java 7+ (lines 858-860) and in StackMapTable generation (line 1149)
        let mut class7 = create_mock_class_file();
        class7.version = Version::Java7 { minor: 0 };
        let m_jsr = static_method(
            vec![
                Instruction::Jsr(4),
                Instruction::Return,
                Instruction::Astore_1,
                Instruction::Ret(1),
            ],
            2,
            2,
        );
        let mut v7 = inference_verifier(&class7, &m_jsr, &MockContext::PERMISSIVE, &allow_cfg);
        assert!(v7.verify().is_err());
        let mut v6_sm = inference_verifier(&class, &m_jsr, &MockContext::PERMISSIVE, &allow_cfg);
        assert!(v6_sm.infer_stack_map_frames().is_err());
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn covers_liveness_cat2_delta_preservation_local_use_def_and_fast_handlers() {
        // local_use_def wide opcodes (lines 593, 600, 619, 626)
        assert_eq!(
            local_use_def(&Instruction::Lload_w(4)),
            (Some((4, true)), None)
        );
        assert_eq!(
            local_use_def(&Instruction::Iinc_w(4, 1)),
            (Some((4, false)), Some((4, false)))
        );
        assert_eq!(
            local_use_def(&Instruction::Istore_w(4)),
            (None, Some((4, false)))
        );
        assert_eq!(
            local_use_def(&Instruction::Lstore_w(4)),
            (None, Some((4, true)))
        );
        assert_eq!(
            local_use_def(&Instruction::Iload_w(4)),
            (Some((4, false)), None)
        );
        assert_eq!(
            local_use_def(&Instruction::Lload(4)),
            (Some((4, true)), None)
        );
        assert_eq!(
            local_use_def(&Instruction::Lstore(4)),
            (None, Some((4, true)))
        );

        // Pruned liveness with category-2 dead locals, interior cat-2 slot, >3 dead locals delta preservation, and exception handler ending at code_length
        let mut class = create_mock_class_file();
        let non_throwable = class.constant_pool.add_class("java/lang/String").unwrap();
        let code = vec![
            Instruction::Lconst_0,  // 0
            Instruction::Lstore_0,  // 1: slots 0..1 (cat2)
            Instruction::Iconst_0,  // 2
            Instruction::Istore_2,  // 3: slot 2
            Instruction::Iconst_0,  // 4
            Instruction::Istore_3,  // 5: slot 3
            Instruction::Iconst_0,  // 6
            Instruction::Istore(4), // 7 (2 bytes): slot 4
            Instruction::Iconst_0,  // 9
            Instruction::Istore(5), // 10 (2 bytes): slot 5
            Instruction::Iconst_0,  // 12
            Instruction::Ifeq(4),   // 13 (3 bytes) -> target 17
            Instruction::Return,    // 16
            // target 17: reads slot 5 only, then branch to 23 where nothing is read (preserves >3 dead locals + interior cat2!)
            Instruction::Iload(5), // 17 (2 bytes)
            Instruction::Ifeq(4),  // 19 (3 bytes) -> target 23
            Instruction::Return,   // 22
            Instruction::Return,   // 23
            Instruction::Pop,      // 24 (handler)
            Instruction::Return,   // 25 (code_length = 26)
        ];
        let method = Method {
            access_flags: MethodAccessFlags::STATIC,
            name_index: class.constant_pool.add_utf8("pruneTest").unwrap(),
            descriptor_index: class.constant_pool.add_utf8("()V").unwrap(),
            attributes: vec![Attribute::Code {
                name_index: class.constant_pool.add_utf8("Code").unwrap(),
                max_stack: 4,
                max_locals: 8,
                code,
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 0..26,
                    handler_pc: 24,
                    catch_type: 0,
                }],
                attributes: Vec::new(),
            }],
        };
        let cfg = VerifierConfig::default();
        let mut v = inference_verifier(&class, &method, &MockContext::PERMISSIVE, &cfg);
        assert!(v.infer_stack_map_frames_pruned().is_ok());

        // Unreachable code in infer_stack_map_frames_pruned (lines 927-931)
        let unreachable_m = static_method(
            vec![Instruction::Goto(4), Instruction::Nop, Instruction::Return],
            2,
            2,
        );
        let mut v_unreach =
            inference_verifier(&class, &unreachable_m, &MockContext::PERMISSIVE, &cfg);
        assert!(v_unreach.infer_stack_map_frames_pruned().is_err());

        // Inference iteration limit exceeded in infer_block_with (line 1251)
        let zero_iter_cfg = VerifierConfig {
            max_inference_iterations: 0,
            ..VerifierConfig::default()
        };
        let loop_m = static_method(vec![Instruction::Return], 1, 1);
        let mut v_iter =
            inference_verifier(&class, &loop_m, &MockContext::PERMISSIVE, &zero_iter_cfg);
        assert!(v_iter.verify().is_err());

        // Non-Throwable catch type in process_exception_handlers_fast (lines 1798-1800)
        let bad_exc_m = Method {
            access_flags: MethodAccessFlags::STATIC,
            name_index: method.name_index,
            descriptor_index: method.descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: class.constant_pool.add_utf8("Code").unwrap(),
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Nop,
                    Instruction::Return,
                    Instruction::Pop,
                    Instruction::Return,
                ],
                exception_table: vec![ExceptionTableEntry {
                    range_pc: 0..2,
                    handler_pc: 2,
                    catch_type: non_throwable,
                }],
                attributes: Vec::new(),
            }],
        };
        let mut v_exc = inference_verifier(&class, &bad_exc_m, &MockContext::STRICT, &cfg);
        assert!(v_exc.verify().is_err());
    }
}
