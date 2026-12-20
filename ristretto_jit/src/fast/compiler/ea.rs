//! Intraprocedural Escape Analysis (Lock Elision + Scalar Replacement) over the planned inline
//! tree of a compiled [`FastFunction`](crate::fast::abi::FastFunction).
//!
//! Runs a fast forward abstract-interpretation fixpoint over the root method and all planned
//! direct/CHA inlined callees, tracking every `new` allocation site `(scope_id, bci)`:
//! - **Lock Elision (`no_escape_lock_sites`)**: any `new` object proven never to escape the
//!   compiled method (never stored in heap/static/array fields, never passed to non-inlined calls,
//!   never returned from the root method, never thrown) has all `monitorenter`/`monitorexit` and
//!   inlined `synchronized` locks elided.
//! - **Scalar Replacement (`scalar_allocs`, `scalar_field_access`)**: any `NoEscape` allocation
//!   of a concrete, initialized, non-finalizable, non-`Reference` class (with `<= MAX_SCALAR_FIELDS`
//!   non-volatile resolved fields) that is never compared by identity (`if_acmp*`), never tested
//!   with `checkcast`/`instanceof`, never passed into a speculative/CHA-guarded inline fallback,
//!   never lives across a `try`/`catch` scope, and never has two simultaneously live instances
//!   has its heap allocation eliminated and its fields promoted directly to Cranelift SSA variables.

use super::{
    InlineCalleeKind, InlinePlanEntry, InlineProvider, ResolvedAllocInfo, call_target_info,
    classify_intrinsic,
};
use crate::fast::abi::FastFieldKind;
use crate::fast::wasm_backend::CompileTarget;
use crate::instruction::{CallTarget, call_signature};
use crate::local_type::LocalType;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{BaseType, ClassFile, Constant, FieldType, Method, MethodAccessFlags};
use std::collections::VecDeque;

/// Maximum instance field count eligible for scalar replacement into Cranelift SSA variables.
const MAX_SCALAR_FIELDS: usize = 24;

/// Unique allocation site identity `(scope_id, bci)` within a compiled method's inline tree.
pub(super) type AllocKey = (usize, usize);

/// Abstract reference lattice tracked per operand-stack slot and local variable slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AbsVal {
    /// Non-reference primitive, uninitialized slot, or bottom of the lattice.
    TopNonRef,
    /// Exact unique allocation site `(scope_id, bci)`.
    Alloc(AllocKey),
    /// Unknown or potentially escaping reference (parameter, heap load, null, or merged refs).
    Escaped,
}

impl AbsVal {
    fn join(self, other: Self, escaped: &mut AHashSet<AllocKey>) -> Self {
        if self == other {
            return self;
        }
        match (self, other) {
            (Self::TopNonRef, x) | (x, Self::TopNonRef) => x,
            (Self::Alloc(a), Self::Alloc(b)) => {
                escaped.insert(a);
                escaped.insert(b);
                Self::Escaped
            }
            (Self::Alloc(a), Self::Escaped) | (Self::Escaped, Self::Alloc(a)) => {
                escaped.insert(a);
                Self::Escaped
            }
            (Self::Escaped, Self::Escaped) => Self::Escaped,
        }
    }
}

/// Abstract JVM frame state at a basic-block boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
struct FrameAbs {
    locals: Vec<AbsVal>,
    stack: Vec<AbsVal>,
}

impl FrameAbs {
    fn merge_from(&mut self, other: &Self, escaped: &mut AHashSet<AllocKey>) -> bool {
        let mut changed = false;
        let n_loc = self.locals.len().min(other.locals.len());
        for i in 0..n_loc {
            let merged = self.locals[i].join(other.locals[i], escaped);
            if merged != self.locals[i] {
                self.locals[i] = merged;
                changed = true;
            }
        }
        if self.stack.len() == other.stack.len() {
            for i in 0..self.stack.len() {
                let merged = self.stack[i].join(other.stack[i], escaped);
                if merged != self.stack[i] {
                    self.stack[i] = merged;
                    changed = true;
                }
            }
        } else {
            for &v in self.stack.iter().chain(other.stack.iter()) {
                if let AbsVal::Alloc(k) = v {
                    escaped.insert(k);
                }
            }
            for s in &mut self.stack {
                if *s != AbsVal::Escaped {
                    *s = AbsVal::Escaped;
                    changed = true;
                }
            }
        }
        changed
    }
}

/// Finalized escape-analysis plan consumed during Cranelift IR lowering.
#[derive(Default)]
pub(super) struct EaPlan {
    /// Allocations proven never to escape the compiled root method (eligible for lock elision).
    pub(super) no_escape_allocs: AHashSet<AllocKey>,
    /// Allocations eligible for full scalar replacement into Cranelift SSA variables.
    pub(super) scalar_allocs: AHashMap<AllocKey, ResolvedAllocInfo>,
    /// `(scope_id, bci)` of `Monitorenter`, `Monitorexit`, or inlined `synchronized` `Invoke*`
    /// sites whose monitor object is proven `NoEscape` (locks completely elided!).
    pub(super) no_escape_lock_sites: AHashSet<(usize, usize)>,
    /// `(scope_id, bci)` of `Getfield` / `Putfield` accessing a field on a scalar-replaced object.
    pub(super) scalar_field_access: AHashMap<(usize, usize), (AllocKey, u32, FastFieldKind)>,
    /// `(scope_id, bci)` of `Ifnull` / `Ifnonnull` testing a scalar-replaced object (always non-null).
    pub(super) scalar_non_null_branches: AHashSet<(usize, usize)>,
    /// `(scope_id, bci)` of CHA-inlined `invokevirtual` sites whose receiver is a scalar-replaced
    /// exact allocation (so no `CallIc::INLINED` invalidated fallback is emitted for it).
    pub(super) scalar_exact_cha_sites: AHashSet<(usize, usize)>,
    /// `(scope_id, bci)` of `Invoke*` (or `Object.<init>`) sites whose receiver is a
    /// scalar-replaced allocation (guaranteed non-null even when reloaded via SSA local vars).
    pub(super) scalar_non_null_calls: AHashSet<(usize, usize)>,
    /// Total number of `FastFieldKind::Reference` fields across all scalar-replaced allocations
    /// (reserved in `FastShadowFrame` root capacity so GC traces all virtual object ref fields).
    pub(super) extra_shadow_ref_roots: usize,
}

impl EaPlan {
    /// Returns `true` if `getfield`/`putfield` at `(scope_id, bci)` operates on a scalar-replaced
    /// virtual object, yielding `(alloc_key, byte_offset, field_kind)`.
    #[inline]
    pub(super) fn scalar_field(
        &self,
        scope_id: usize,
        bci: usize,
    ) -> Option<(AllocKey, u32, FastFieldKind)> {
        self.scalar_field_access.get(&(scope_id, bci)).copied()
    }
}

struct EaCollector<'a> {
    isa: CompileTarget<'a>,
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), InlinePlanEntry>,
    alloc_infos: AHashMap<AllocKey, Option<ResolvedAllocInfo>>,
    escaped: AHashSet<AllocKey>,
    not_scalar: AHashSet<AllocKey>,
    lock_candidates: AHashMap<(usize, usize), AbsVal>,
    field_candidates: AHashMap<(usize, usize), (AbsVal, u32, FastFieldKind)>,
    null_branch_candidates: AHashMap<(usize, usize), AbsVal>,
    cha_recv_candidates: AHashMap<(usize, usize), AbsVal>,
    call_recv_candidates: AHashMap<(usize, usize), AbsVal>,
    aborted: bool,
}

impl EaCollector<'_> {
    fn mark_escaped(&mut self, val: AbsVal) {
        if let AbsVal::Alloc(k) = val {
            self.escaped.insert(k);
            self.not_scalar.insert(k);
        }
    }

    fn mark_not_scalar(&mut self, val: AbsVal) {
        if let AbsVal::Alloc(k) = val {
            self.not_scalar.insert(k);
        }
    }

    fn record_lock_candidate(&mut self, site: (usize, usize), val: AbsVal) {
        match self.lock_candidates.get(&site).copied() {
            None => {
                self.lock_candidates.insert(site, val);
            }
            Some(prev) => {
                let merged = prev.join(val, &mut self.escaped);
                self.lock_candidates.insert(site, merged);
            }
        }
    }

    fn record_field_candidate(
        &mut self,
        site: (usize, usize),
        recv: AbsVal,
        byte_offset: u32,
        kind: FastFieldKind,
    ) {
        match self.field_candidates.get(&site).copied() {
            None => {
                self.field_candidates
                    .insert(site, (recv, byte_offset, kind));
            }
            Some((prev, off, k)) => {
                let merged = prev.join(recv, &mut self.escaped);
                if off != byte_offset || k != kind {
                    self.mark_not_scalar(prev);
                    self.mark_not_scalar(recv);
                }
                self.field_candidates.insert(site, (merged, off, k));
            }
        }
    }

    fn record_null_branch(&mut self, site: (usize, usize), val: AbsVal) {
        match self.null_branch_candidates.get(&site).copied() {
            None => {
                self.null_branch_candidates.insert(site, val);
            }
            Some(prev) => {
                let merged = prev.join(val, &mut self.escaped);
                self.null_branch_candidates.insert(site, merged);
            }
        }
    }

    fn record_cha_recv(&mut self, site: (usize, usize), val: AbsVal) {
        let merged = self
            .cha_recv_candidates
            .get(&site)
            .copied()
            .map_or(val, |p| p.join(val, &mut self.escaped));
        self.cha_recv_candidates.insert(site, merged);
    }

    fn record_call_recv(&mut self, site: (usize, usize), val: AbsVal) {
        let merged = self
            .call_recv_candidates
            .get(&site)
            .copied()
            .map_or(val, |p| p.join(val, &mut self.escaped));
        self.call_recv_candidates.insert(site, merged);
    }

    fn is_alloc_live_at(
        state: &FrameAbs,
        liveness: Option<&ReferenceLiveness>,
        bci: usize,
        key: AllocKey,
    ) -> bool {
        if state.stack.contains(&AbsVal::Alloc(key)) {
            return true;
        }
        if let Some(liv) = liveness {
            liv.at(bci).is_ok_and(|mut locs| {
                locs.any(|l| state.locals.get(l) == Some(&AbsVal::Alloc(key)))
            })
        } else {
            state.locals.contains(&AbsVal::Alloc(key))
        }
    }

    fn handle_call(
        &mut self,
        scope_id: usize,
        bci: usize,
        declaring_class_ptr: usize,
        cp: &ristretto_classfile::ConstantPool<'_>,
        target: CallTarget,
        state: &mut FrameAbs,
        liveness: Option<&ReferenceLiveness>,
    ) -> Option<()> {
        let (cp_idx, has_recv, kind_code) = call_target_info(target);
        let (ps, rt) = call_signature(cp, target).ok()?;
        let total = ps.len() + usize::from(has_recv);
        let mut call_args = Vec::with_capacity(total);
        for _ in 0..total {
            call_args.push(state.stack.pop().unwrap_or(AbsVal::Escaped));
        }
        call_args.reverse();
        let ret_is_ref = matches!(rt, Some(FieldType::Object(_) | FieldType::Array(_)));

        if let Some(intr) = classify_intrinsic(
            cp,
            target,
            self.inliner.is_object_init_noop(declaring_class_ptr),
            self.isa.has_native_fma(),
        ) {
            if matches!(intr, super::KnownIntrinsic::ObjectInit) {
                if let Some(&recv) = call_args.first() {
                    self.record_call_recv((scope_id, bci), recv);
                }
            } else {
                for &a in &call_args {
                    self.mark_escaped(a);
                }
            }
            if rt.is_some() {
                state.stack.push(if ret_is_ref {
                    AbsVal::Escaped
                } else {
                    AbsVal::TopNonRef
                });
            }
            return Some(());
        }

        let Some(plan_entry) = self.inline_plan.get(&(scope_id, bci)).cloned() else {
            for &a in &call_args {
                self.mark_escaped(a);
            }
            if self.isa.name() == "wasm32" {
                for &v in state.locals.iter().chain(state.stack.iter()) {
                    if let AbsVal::Alloc(k) = v {
                        self.not_scalar.insert(k);
                    }
                }
            }
            if rt.is_some() {
                state.stack.push(if ret_is_ref {
                    AbsVal::Escaped
                } else {
                    AbsVal::TopNonRef
                });
            }
            return Some(());
        };

        match plan_entry {
            InlinePlanEntry::Unconditional {
                child_scope_id,
                kind,
                ..
            } => {
                let mut child_ret: Option<AbsVal> = None;
                let mut child_is_sync = false;
                let is_cha = kind == InlineCalleeKind::ChaSpeculative;
                let inliner = self.inliner;
                let mut run = |callee_cf: &ClassFile<'_>,
                               callee_method: &Method,
                               callee_class_ptr: usize,
                               _callee_method_ptr: usize,
                               _callee_kind: InlineCalleeKind,
                               _owner: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>| {
                    child_is_sync = callee_method
                        .access_flags
                        .contains(MethodAccessFlags::SYNCHRONIZED)
                        && !callee_method
                            .access_flags
                            .contains(MethodAccessFlags::STATIC);
                    child_ret = self.analyze_scope(
                        child_scope_id,
                        callee_cf,
                        callee_method,
                        callee_class_ptr,
                        &call_args,
                        false,
                    );
                };
                if !inliner.with_inline_callee(declaring_class_ptr, kind_code, cp_idx, &mut run) {
                    for &a in &call_args {
                        self.mark_escaped(a);
                    }
                }
                if self.aborted {
                    return None;
                }
                if has_recv && let Some(&recv) = call_args.first() {
                    self.record_call_recv((scope_id, bci), recv);
                }
                if is_cha {
                    for (arg_i, &a) in call_args.iter().enumerate() {
                        if arg_i == 0 && has_recv {
                            self.record_cha_recv((scope_id, bci), a);
                        } else {
                            self.mark_not_scalar(a);
                        }
                    }
                }
                if child_is_sync && let Some(&recv) = call_args.first() {
                    self.record_lock_candidate((scope_id, bci), recv);
                }
                if let Some(AbsVal::Alloc(ret_key)) = child_ret
                    && Self::is_alloc_live_at(state, liveness, bci, ret_key)
                {
                    self.not_scalar.insert(ret_key);
                }
                if rt.is_some() {
                    state.stack.push(if ret_is_ref {
                        child_ret.unwrap_or(AbsVal::Escaped)
                    } else {
                        AbsVal::TopNonRef
                    });
                }
            }
            InlinePlanEntry::Guarded { .. } => {
                for &a in &call_args {
                    self.mark_escaped(a);
                }
                if rt.is_some() {
                    state.stack.push(if ret_is_ref {
                        AbsVal::Escaped
                    } else {
                        AbsVal::TopNonRef
                    });
                }
            }
        }
        Some(())
    }

    /// Analyzes one method scope `(scope_id, class_file, method, declaring_class_ptr)` with
    /// incoming argument abstract values `arg_vals`, returning the merged abstract return value
    /// (if the method returns a reference).
    #[expect(
        clippy::too_many_lines,
        reason = "abstract bytecode interpreter covers all JVM stack, local, field, monitor, and call ops"
    )]
    fn analyze_scope(
        &mut self,
        scope_id: usize,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        arg_vals: &[AbsVal],
        is_root: bool,
    ) -> Option<AbsVal> {
        let Some((max_locals, instructions, exception_table)) =
            method.attributes.iter().find_map(|attr| {
                if let Attribute::Code {
                    max_locals,
                    code,
                    exception_table,
                    ..
                } = attr
                {
                    Some((usize::from(*max_locals), code, exception_table))
                } else {
                    None
                }
            })
        else {
            for &v in arg_vals {
                self.mark_escaped(v);
            }
            return Some(AbsVal::Escaped);
        };

        let has_handlers = !exception_table.is_empty();
        if has_handlers {
            // Conservatively disable scalar replacement for allocations entering a `try/catch`
            // scope while still allowing lock elision on provably non-escaping allocations.
            for &v in arg_vals {
                self.mark_not_scalar(v);
            }
        }

        let cp = &class_file.constant_pool;
        let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);
        let desc = cp.try_get_utf8(method.descriptor_index).ok()?;
        let (param_types, ret_type) = FieldType::parse_method_descriptor(desc).ok()?;
        let returns_ref = matches!(ret_type, Some(FieldType::Object(_) | FieldType::Array(_)));
        let method_name = cp
            .try_get_utf8(method.name_index)
            .ok()
            .map(|s| s.to_str_lossy());
        let is_init = method_name.as_deref() == Some("<init>");

        // Map byte offsets -> instruction indices for fast CFG stepping.
        let mut pc_to_idx: AHashMap<usize, usize> = AHashMap::default();
        let mut idx_to_pc: Vec<usize> = Vec::with_capacity(instructions.len());
        let mut all_ref_locals: AHashSet<usize> = AHashSet::default();
        for (idx, (bci, ins)) in Instruction::with_offsets(instructions).enumerate() {
            pc_to_idx.insert(bci, idx);
            idx_to_pc.push(bci);
            if let Ok(Some((loc_idx, FieldType::Object(_) | FieldType::Array(_)))) =
                ins.local_type()
            {
                all_ref_locals.insert(loc_idx);
            }
        }

        // Seed initial local slots from incoming arguments.
        let mut entry_locals = vec![AbsVal::TopNonRef; max_locals];
        let mut slot = 0usize;
        let mut arg_iter = arg_vals.iter().copied();
        if !is_static {
            let v = arg_iter.next().unwrap_or(AbsVal::Escaped);
            if slot < entry_locals.len() {
                entry_locals[slot] = v;
            }
            all_ref_locals.insert(slot);
            slot += 1;
        }
        for ft in &param_types {
            let v = arg_iter.next().unwrap_or(AbsVal::Escaped);
            let is_ref = matches!(ft, FieldType::Object(_) | FieldType::Array(_));
            if slot < entry_locals.len() {
                entry_locals[slot] = if is_ref { v } else { AbsVal::TopNonRef };
            }
            if is_ref {
                all_ref_locals.insert(slot);
            }
            slot += match ft {
                FieldType::Base(BaseType::Long | BaseType::Double) => 2,
                _ => 1,
            };
        }

        let liveness = ReferenceLiveness::new(
            instructions,
            exception_table,
            all_ref_locals.into_iter().collect(),
        )
        .ok();

        let mut in_states: Vec<Option<FrameAbs>> = vec![None; instructions.len()];
        in_states[0] = Some(FrameAbs {
            locals: entry_locals,
            stack: Vec::new(),
        });

        let mut worklist = VecDeque::new();
        let mut in_queue = vec![false; instructions.len()];
        worklist.push_back(0usize);
        in_queue[0] = true;

        let max_steps = instructions.len().saturating_mul(8).max(64);
        let mut steps = 0usize;
        let mut merged_return: Option<AbsVal> = None;

        while let Some(idx) = worklist.pop_front() {
            in_queue[idx] = false;
            steps += 1;
            if steps > max_steps {
                // Non-converging complex CFG: conservatively abort EA so no partially-analyzed
                // allocation in locals or unvisited blocks can be treated as non-escaping.
                self.aborted = true;
                return returns_ref.then_some(AbsVal::Escaped);
            }
            let Some(mut state) = in_states[idx].clone() else {
                continue;
            };
            let bci = idx_to_pc[idx];
            let ins = &instructions[idx];

            // Propagate pre-instruction locals across exception edges covering `bci`.
            // Seeding exception handlers with synthetic `Escaped` locals would hide allocations
            // live across `try` regions from downstream escapes and cause unbalanced lock elision
            // between `monitorenter` in the `try` block and `monitorexit` in the handler.
            if has_handlers && let Ok(bci_u16) = u16::try_from(bci) {
                for exc in exception_table {
                    if exc.range_pc.contains(&bci_u16)
                        && let Some(&h_idx) = pc_to_idx.get(&usize::from(exc.handler_pc))
                    {
                        let exc_state = FrameAbs {
                            locals: state.locals.clone(),
                            stack: vec![AbsVal::Escaped],
                        };
                        let changed = if let Some(existing) = &mut in_states[h_idx] {
                            existing.merge_from(&exc_state, &mut self.escaped)
                        } else {
                            in_states[h_idx] = Some(exc_state);
                            true
                        };
                        if changed && !in_queue[h_idx] {
                            in_queue[h_idx] = true;
                            worklist.push_back(h_idx);
                        }
                    }
                }
            }

            let pop = |s: &mut Vec<AbsVal>| -> AbsVal { s.pop().unwrap_or(AbsVal::Escaped) };
            let mut fallthrough = true;
            let mut branch_targets: Vec<usize> = Vec::new();

            match ins {
                Instruction::Nop
                | Instruction::Wide
                | Instruction::Iinc(_, _)
                | Instruction::Iinc_w(_, _) => {}
                Instruction::Aconst_null => state.stack.push(AbsVal::Escaped),
                Instruction::Iconst_m1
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
                | Instruction::Iload(_)
                | Instruction::Iload_w(_)
                | Instruction::Iload_0
                | Instruction::Iload_1
                | Instruction::Iload_2
                | Instruction::Iload_3
                | Instruction::Lload(_)
                | Instruction::Lload_w(_)
                | Instruction::Lload_0
                | Instruction::Lload_1
                | Instruction::Lload_2
                | Instruction::Lload_3
                | Instruction::Fload(_)
                | Instruction::Fload_w(_)
                | Instruction::Fload_0
                | Instruction::Fload_1
                | Instruction::Fload_2
                | Instruction::Fload_3
                | Instruction::Dload(_)
                | Instruction::Dload_w(_)
                | Instruction::Dload_0
                | Instruction::Dload_1
                | Instruction::Dload_2
                | Instruction::Dload_3 => state.stack.push(AbsVal::TopNonRef),
                Instruction::Ldc(cp_idx) => {
                    let v = match cp.get(u16::from(*cp_idx)) {
                        Some(Constant::Integer(_) | Constant::Float(_)) => AbsVal::TopNonRef,
                        _ => AbsVal::Escaped,
                    };
                    state.stack.push(v);
                }
                Instruction::Ldc_w(cp_idx) => {
                    let v = match cp.get(*cp_idx) {
                        Some(Constant::Integer(_) | Constant::Float(_)) => AbsVal::TopNonRef,
                        _ => AbsVal::Escaped,
                    };
                    state.stack.push(v);
                }
                Instruction::Aload_0
                | Instruction::Aload_1
                | Instruction::Aload_2
                | Instruction::Aload_3
                | Instruction::Aload(_)
                | Instruction::Aload_w(_) => {
                    let loc = match *ins {
                        Instruction::Aload_1 => 1,
                        Instruction::Aload_2 => 2,
                        Instruction::Aload_3 => 3,
                        Instruction::Aload(i) => usize::from(i),
                        Instruction::Aload_w(i) => usize::from(i),
                        _ => 0,
                    };
                    let v = state.locals.get(loc).copied().unwrap_or(AbsVal::Escaped);
                    state.stack.push(v);
                }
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
                | Instruction::Dstore_3 => {
                    let _ = pop(&mut state.stack);
                    let loc = store_local_idx(ins);
                    if let Some(s) = state.locals.get_mut(loc) {
                        *s = AbsVal::TopNonRef;
                    }
                }
                Instruction::Astore_0
                | Instruction::Astore_1
                | Instruction::Astore_2
                | Instruction::Astore_3
                | Instruction::Astore(_)
                | Instruction::Astore_w(_) => {
                    let v = pop(&mut state.stack);
                    let loc = store_local_idx(ins);
                    if let Some(s) = state.locals.get_mut(loc) {
                        *s = v;
                    }
                }
                Instruction::Pop => {
                    let _ = pop(&mut state.stack);
                }
                Instruction::Dup => {
                    let top = state.stack.last().copied().unwrap_or(AbsVal::Escaped);
                    state.stack.push(top);
                }
                Instruction::Dup_x1 => {
                    let v1 = pop(&mut state.stack);
                    let v2 = pop(&mut state.stack);
                    state.stack.push(v1);
                    state.stack.push(v2);
                    state.stack.push(v1);
                }
                Instruction::Swap => {
                    let len = state.stack.len();
                    if len >= 2 {
                        state.stack.swap(len - 1, len - 2);
                    }
                }
                Instruction::Pop2
                | Instruction::Dup_x2
                | Instruction::Dup2
                | Instruction::Dup2_x1
                | Instruction::Dup2_x2 => {
                    // Category-2-dependent stack permutations: conservatively abort EA so earlier
                    // allocations stored in locals or unvisited blocks cannot be treated as
                    // non-escaping or scalar-replaced.
                    self.aborted = true;
                    return returns_ref.then_some(AbsVal::Escaped);
                }
                Instruction::Iaload
                | Instruction::Laload
                | Instruction::Faload
                | Instruction::Daload
                | Instruction::Baload
                | Instruction::Caload
                | Instruction::Saload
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
                | Instruction::Dcmpg => {
                    let _ = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                    state.stack.push(AbsVal::TopNonRef);
                }
                Instruction::Aaload => {
                    let _ = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                    state.stack.push(AbsVal::Escaped);
                }
                Instruction::Iastore
                | Instruction::Lastore
                | Instruction::Fastore
                | Instruction::Dastore
                | Instruction::Bastore
                | Instruction::Castore
                | Instruction::Sastore => {
                    let _ = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                }
                Instruction::Aastore => {
                    let val = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                    self.mark_escaped(val);
                }
                Instruction::Ineg
                | Instruction::Lneg
                | Instruction::Fneg
                | Instruction::Dneg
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
                | Instruction::Arraylength
                | Instruction::Instanceof(_) => {
                    let v = pop(&mut state.stack);
                    self.mark_not_scalar(v);
                    state.stack.push(AbsVal::TopNonRef);
                }
                Instruction::New(cp_idx) => {
                    let key: AllocKey = (scope_id, bci);
                    // Check if an older instance of this exact allocation site is still live!
                    if Self::is_alloc_live_at(&state, liveness.as_ref(), bci, key) {
                        // Two simultaneously live instances of `key` would alias SSA variables!
                        self.not_scalar.insert(key);
                    }
                    if has_handlers {
                        self.not_scalar.insert(key);
                    }
                    let info = self.alloc_infos.entry(key).or_insert_with(|| {
                        self.inliner
                            .resolve_alloc_info(declaring_class_ptr, *cp_idx)
                    });
                    let scalar_ok = info.as_ref().is_some_and(|ri| {
                        ri.is_initialized
                            && !ri.is_finalizable
                            && !ri.is_reference_subclass
                            && ri.fields.len() <= MAX_SCALAR_FIELDS
                            && ri.fields.iter().all(|f| !f.is_volatile)
                    });
                    if !scalar_ok {
                        self.not_scalar.insert(key);
                    }
                    state.stack.push(AbsVal::Alloc(key));
                }
                Instruction::Newarray(_) | Instruction::Anewarray(_) => {
                    let _ = pop(&mut state.stack);
                    state.stack.push(AbsVal::Escaped);
                }
                Instruction::Multianewarray(_, dims) => {
                    for _ in 0..*dims {
                        let _ = pop(&mut state.stack);
                    }
                    state.stack.push(AbsVal::Escaped);
                }
                Instruction::Getstatic(cp_idx) => {
                    let is_ref = field_ref_is_object(cp, *cp_idx);
                    state.stack.push(if is_ref {
                        AbsVal::Escaped
                    } else {
                        AbsVal::TopNonRef
                    });
                }
                Instruction::Putstatic(_) => {
                    let val = pop(&mut state.stack);
                    self.mark_escaped(val);
                }
                Instruction::Getfield(cp_idx) => {
                    let recv = pop(&mut state.stack);
                    let is_ref = field_ref_is_object(cp, *cp_idx);
                    if let Some(resolved) = self
                        .inliner
                        .resolve_instance_field(declaring_class_ptr, *cp_idx)
                        && !resolved.is_volatile
                    {
                        self.record_field_candidate(
                            (scope_id, bci),
                            recv,
                            resolved.byte_offset,
                            resolved.field_kind,
                        );
                    } else {
                        self.mark_not_scalar(recv);
                    }
                    state.stack.push(if is_ref {
                        AbsVal::Escaped
                    } else {
                        AbsVal::TopNonRef
                    });
                }
                Instruction::Putfield(cp_idx) => {
                    let val = pop(&mut state.stack);
                    let recv = pop(&mut state.stack);
                    // Value stored into any field escapes (unless we tracked field points-to, which
                    // we intentionally keep simple and 100% sound!). Receiver `recv` does NOT escape!
                    self.mark_escaped(val);
                    if let Some(resolved) = self
                        .inliner
                        .resolve_instance_field(declaring_class_ptr, *cp_idx)
                        && !resolved.is_volatile
                        && (!resolved.is_final
                            || (is_init && declaring_class_ptr == resolved.declaring_class_ptr))
                    {
                        self.record_field_candidate(
                            (scope_id, bci),
                            recv,
                            resolved.byte_offset,
                            resolved.field_kind,
                        );
                    } else {
                        self.mark_not_scalar(recv);
                    }
                }
                Instruction::Checkcast(_) => {
                    let top = state.stack.last().copied().unwrap_or(AbsVal::Escaped);
                    self.mark_not_scalar(top);
                }
                Instruction::Monitorenter | Instruction::Monitorexit => {
                    let obj = pop(&mut state.stack);
                    self.record_lock_candidate((scope_id, bci), obj);
                }
                Instruction::Ifnull(off) | Instruction::Ifnonnull(off) => {
                    let obj = pop(&mut state.stack);
                    self.record_null_branch((scope_id, bci), obj);
                    if let Ok(t_pc) =
                        usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(*off))
                        && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                    {
                        branch_targets.push(t_idx);
                    }
                }
                Instruction::If_acmpeq(off) | Instruction::If_acmpne(off) => {
                    let rhs = pop(&mut state.stack);
                    let lhs = pop(&mut state.stack);
                    self.mark_not_scalar(lhs);
                    self.mark_not_scalar(rhs);
                    if let Ok(t_pc) =
                        usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(*off))
                        && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                    {
                        branch_targets.push(t_idx);
                    }
                }
                Instruction::Ifeq(off)
                | Instruction::Ifne(off)
                | Instruction::Iflt(off)
                | Instruction::Ifge(off)
                | Instruction::Ifgt(off)
                | Instruction::Ifle(off) => {
                    let _ = pop(&mut state.stack);
                    if let Ok(t_pc) =
                        usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(*off))
                        && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                    {
                        branch_targets.push(t_idx);
                    }
                }
                Instruction::If_icmpeq(off)
                | Instruction::If_icmpne(off)
                | Instruction::If_icmplt(off)
                | Instruction::If_icmpge(off)
                | Instruction::If_icmpgt(off)
                | Instruction::If_icmple(off) => {
                    let _ = pop(&mut state.stack);
                    let _ = pop(&mut state.stack);
                    if let Ok(t_pc) =
                        usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(*off))
                        && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                    {
                        branch_targets.push(t_idx);
                    }
                }
                Instruction::Goto(off) => {
                    if let Ok(t_pc) =
                        usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(*off))
                        && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                    {
                        branch_targets.push(t_idx);
                    }
                    fallthrough = false;
                }
                Instruction::Goto_w(off) => {
                    if let Ok(t_pc) =
                        usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(*off))
                        && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                    {
                        branch_targets.push(t_idx);
                    }
                    fallthrough = false;
                }
                Instruction::Tableswitch(ts) => {
                    let _ = pop(&mut state.stack);
                    for off in std::iter::once(ts.default).chain(ts.offsets.iter().copied()) {
                        if let Ok(t_pc) =
                            usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(off))
                            && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                        {
                            branch_targets.push(t_idx);
                        }
                    }
                    fallthrough = false;
                }
                Instruction::Lookupswitch(ls) => {
                    let _ = pop(&mut state.stack);
                    for off in std::iter::once(ls.default).chain(ls.pairs.values().copied()) {
                        if let Ok(t_pc) =
                            usize::try_from(i64::try_from(bci).unwrap_or(0) + i64::from(off))
                            && let Some(&t_idx) = pc_to_idx.get(&t_pc)
                        {
                            branch_targets.push(t_idx);
                        }
                    }
                    fallthrough = false;
                }
                Instruction::Return => {
                    fallthrough = false;
                }
                Instruction::Ireturn
                | Instruction::Lreturn
                | Instruction::Freturn
                | Instruction::Dreturn => {
                    let _ = pop(&mut state.stack);
                    fallthrough = false;
                }
                Instruction::Areturn => {
                    let ret = pop(&mut state.stack);
                    if is_root {
                        self.mark_escaped(ret);
                    } else {
                        merged_return = Some(match merged_return {
                            None => ret,
                            Some(prev) => prev.join(ret, &mut self.escaped),
                        });
                    }
                    fallthrough = false;
                }
                Instruction::Athrow => {
                    let exc = pop(&mut state.stack);
                    self.mark_escaped(exc);
                    fallthrough = false;
                }
                Instruction::Invokedynamic(cp_idx) => {
                    if let Ok((_, nat_idx)) = cp.try_get_invoke_dynamic(*cp_idx)
                        && let Ok((_, desc_idx)) = cp.try_get_name_and_type(*nat_idx)
                        && let Ok(d) = cp.try_get_utf8(*desc_idx)
                        && let Ok((ps, rt)) = FieldType::parse_method_descriptor(d)
                    {
                        for _ in 0..ps.len() {
                            let a = pop(&mut state.stack);
                            self.mark_escaped(a);
                        }
                        if let Some(r) = rt {
                            let is_ref = matches!(r, FieldType::Object(_) | FieldType::Array(_));
                            state.stack.push(if is_ref {
                                AbsVal::Escaped
                            } else {
                                AbsVal::TopNonRef
                            });
                        }
                    }
                }
                _ => {
                    if let Some(target) = CallTarget::from_instruction(ins) {
                        if self
                            .handle_call(
                                scope_id,
                                bci,
                                declaring_class_ptr,
                                cp,
                                target,
                                &mut state,
                                liveness.as_ref(),
                            )
                            .is_none()
                        {
                            self.aborted = true;
                            return returns_ref.then_some(AbsVal::Escaped);
                        }
                    } else {
                        self.aborted = true;
                        return returns_ref.then_some(AbsVal::Escaped);
                    }
                }
            }

            if fallthrough && idx + 1 < instructions.len() {
                branch_targets.push(idx + 1);
            }
            for target_idx in branch_targets {
                if self.isa.name() == "wasm32" && target_idx <= idx {
                    for &v in state.locals.iter().chain(state.stack.iter()) {
                        if let AbsVal::Alloc(k) = v {
                            self.not_scalar.insert(k);
                        }
                    }
                }
                let changed = if let Some(existing) = &mut in_states[target_idx] {
                    existing.merge_from(&state, &mut self.escaped)
                } else {
                    in_states[target_idx] = Some(state.clone());
                    true
                };
                if changed && !in_queue[target_idx] {
                    in_queue[target_idx] = true;
                    worklist.push_back(target_idx);
                }
            }
        }

        returns_ref.then(|| merged_return.unwrap_or(AbsVal::Escaped))
    }
}

fn store_local_idx(ins: &Instruction) -> usize {
    match *ins {
        Instruction::Istore_1
        | Instruction::Lstore_1
        | Instruction::Fstore_1
        | Instruction::Dstore_1
        | Instruction::Astore_1 => 1,
        Instruction::Istore_2
        | Instruction::Lstore_2
        | Instruction::Fstore_2
        | Instruction::Dstore_2
        | Instruction::Astore_2 => 2,
        Instruction::Istore_3
        | Instruction::Lstore_3
        | Instruction::Fstore_3
        | Instruction::Dstore_3
        | Instruction::Astore_3 => 3,
        Instruction::Istore(i)
        | Instruction::Lstore(i)
        | Instruction::Fstore(i)
        | Instruction::Dstore(i)
        | Instruction::Astore(i) => usize::from(i),
        Instruction::Istore_w(i)
        | Instruction::Lstore_w(i)
        | Instruction::Fstore_w(i)
        | Instruction::Dstore_w(i)
        | Instruction::Astore_w(i) => usize::from(i),
        _ => 0,
    }
}

fn field_ref_is_object(cp: &ristretto_classfile::ConstantPool<'_>, cp_idx: u16) -> bool {
    let Some(Constant::FieldRef {
        name_and_type_index,
        ..
    }) = cp.get(cp_idx)
    else {
        return true;
    };
    let Ok((_, desc_idx)) = cp.try_get_name_and_type(*name_and_type_index) else {
        return true;
    };
    let Ok(desc) = cp.try_get_utf8(*desc_idx) else {
        return true;
    };
    matches!(desc.as_bytes().first(), Some(b'L' | b'['))
}

/// Runs intraprocedural escape analysis across the root method and all planned inlined callees,
/// producing the finalized [`EaPlan`] for Lock Elision and Scalar Replacement.
pub(super) fn analyze_escape(
    isa: CompileTarget<'_>,
    inliner: &dyn InlineProvider,
    inline_plan: &AHashMap<(usize, usize), InlinePlanEntry>,
    root_cf: &ClassFile<'_>,
    root_method: &Method,
    root_class_ptr: usize,
) -> EaPlan {
    let mut collector = EaCollector {
        isa,
        inliner,
        inline_plan,
        alloc_infos: AHashMap::default(),
        escaped: AHashSet::default(),
        not_scalar: AHashSet::default(),
        lock_candidates: AHashMap::default(),
        field_candidates: AHashMap::default(),
        null_branch_candidates: AHashMap::default(),
        cha_recv_candidates: AHashMap::default(),
        call_recv_candidates: AHashMap::default(),
        aborted: false,
    };

    // Root method arguments are always conservatively `Escaped`.
    let is_static = root_method.access_flags.contains(MethodAccessFlags::STATIC);
    let arg_count = root_cf
        .constant_pool
        .try_get_utf8(root_method.descriptor_index)
        .ok()
        .and_then(|d| FieldType::parse_method_descriptor(d).ok())
        .map_or(0, |(ps, _)| ps.len() + usize::from(!is_static));
    let root_args = vec![AbsVal::Escaped; arg_count];
    let _ = collector.analyze_scope(0, root_cf, root_method, root_class_ptr, &root_args, true);
    if collector.aborted {
        return EaPlan::default();
    }

    let mut plan = EaPlan::default();
    for (key, info_opt) in collector.alloc_infos {
        if collector.escaped.contains(&key) {
            continue;
        }
        plan.no_escape_allocs.insert(key);
        if !collector.not_scalar.contains(&key)
            && let Some(info) = info_opt
        {
            let ref_fields = info
                .fields
                .iter()
                .filter(|f| f.kind == FastFieldKind::Reference)
                .count();
            plan.extra_shadow_ref_roots += ref_fields;
            plan.scalar_allocs.insert(key, info);
        }
    }

    for (site, val) in collector.lock_candidates {
        if let AbsVal::Alloc(key) = val
            && plan.no_escape_allocs.contains(&key)
        {
            plan.no_escape_lock_sites.insert(site);
        }
    }

    for (site, (val, byte_offset, kind)) in collector.field_candidates {
        if let AbsVal::Alloc(key) = val
            && plan.scalar_allocs.contains_key(&key)
        {
            plan.scalar_field_access
                .insert(site, (key, byte_offset, kind));
        }
    }

    for (site, val) in collector.null_branch_candidates {
        if let AbsVal::Alloc(key) = val
            && plan.scalar_allocs.contains_key(&key)
        {
            plan.scalar_non_null_branches.insert(site);
        }
    }

    for (site, val) in collector.cha_recv_candidates {
        if let AbsVal::Alloc(key) = val
            && plan.scalar_allocs.contains_key(&key)
        {
            plan.scalar_exact_cha_sites.insert(site);
        }
    }

    for (site, val) in collector.call_recv_candidates {
        if let AbsVal::Alloc(key) = val
            && plan.scalar_allocs.contains_key(&key)
        {
            plan.scalar_non_null_calls.insert(site);
        }
    }

    plan
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod tests {
    use super::*;
    use cranelift::codegen::settings::{self, Configurable};
    use ristretto_classfile::{ConstantPool, Version};

    struct TestAllocProvider;

    impl InlineProvider for TestAllocProvider {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            _cp_index: u16,
            _f: &mut super::super::InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }

        fn resolve_alloc_info(&self, _class_ptr: usize, _cp_idx: u16) -> Option<ResolvedAllocInfo> {
            Some(ResolvedAllocInfo {
                type_id: 42,
                alloc_size: 24,
                is_initialized: true,
                is_finalizable: false,
                is_reference_subclass: false,
                fields: Vec::new(),
                owner: None,
            })
        }
    }

    fn build_method_with_perm(perm: Instruction) -> ClassFile<'static> {
        let mut cp = ConstantPool::new();
        let this_class = cp.add_class("TestEa").expect("this");
        let super_class = cp.add_class("java/lang/Object").expect("super");
        let name_idx = cp.add_utf8("make").expect("name");
        let desc_idx = cp.add_utf8("([I)Ljava/lang/Object;").expect("desc");
        let code_name = cp.add_utf8("Code").expect("code");
        let obj_init = cp
            .add_method_ref(super_class, "<init>", "()V")
            .expect("init");
        let code = vec![
            Instruction::New(super_class),
            Instruction::Dup,
            Instruction::Invokespecial(obj_init),
            Instruction::Astore_1,
            Instruction::Aload_0,
            Instruction::Iconst_0,
            perm,
            Instruction::Iaload,
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Iastore,
            Instruction::Aload_1,
            Instruction::Areturn,
        ];
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 4,
                max_locals: 2,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![method],
            ..Default::default()
        }
    }

    #[test]
    fn dup2_and_pop2_abort_escape_analysis_for_local_allocations() {
        let mut flag_builder = settings::builder();
        flag_builder.set("opt_level", "speed").expect("opt");
        let flags = settings::Flags::new(flag_builder);
        let isa = cranelift::native::builder()
            .expect("native isa")
            .finish(flags)
            .expect("finish isa");
        let inline_plan = AHashMap::default();

        for perm in [Instruction::Dup2, Instruction::Pop2] {
            let cf = build_method_with_perm(perm);
            let plan = analyze_escape(
                CompileTarget::Native(isa.as_ref()),
                &TestAllocProvider,
                &inline_plan,
                &cf,
                &cf.methods[0],
                0x1000,
            );
            assert!(plan.scalar_allocs.is_empty());
            assert!(plan.no_escape_allocs.is_empty());
        }
    }

    #[test]
    fn exception_handler_propagates_live_alloc_for_escape_and_lock_elision() {
        use ristretto_classfile::attributes::ExceptionTableEntry;

        let mut flag_builder = settings::builder();
        flag_builder.set("opt_level", "speed").expect("opt");
        let flags = settings::Flags::new(flag_builder);
        let isa = cranelift::native::builder()
            .expect("native isa")
            .finish(flags)
            .expect("finish isa");
        let inline_plan = AHashMap::default();

        // Mirrors javac bytecode for:
        //   Object lock = new Object();
        //   try { synchronized (lock) { throw exc; } } catch (Throwable t) { escape(lock); }
        let mut cp = ConstantPool::new();
        let this_class = cp.add_class("TestSyncCatch").expect("this");
        let obj_class = cp.add_class("java/lang/Object").expect("obj");
        let name_idx = cp.add_utf8("run").expect("name");
        let desc_idx = cp.add_utf8("(Ljava/lang/Throwable;)V").expect("desc");
        let code_name = cp.add_utf8("Code").expect("code");
        let escape_ref = cp
            .add_method_ref(this_class, "escape", "(Ljava/lang/Object;)V")
            .expect("escape");
        let code = vec![
            Instruction::New(obj_class),           // 0
            Instruction::Astore_1,                 // 3: lock = new Object()
            Instruction::Aload_1,                  // 4
            Instruction::Dup,                      // 5
            Instruction::Astore_2,                 // 6
            Instruction::Monitorenter,             // 7
            Instruction::Aload_0,                  // 8
            Instruction::Athrow,                   // 9
            Instruction::Astore_3,                 // 10 (sync catch-all handler)
            Instruction::Aload_2,                  // 11
            Instruction::Monitorexit,              // 12
            Instruction::Aload_3,                  // 13
            Instruction::Athrow,                   // 14
            Instruction::Astore_2,                 // 15 (outer catch handler)
            Instruction::Aload_1,                  // 16
            Instruction::Invokestatic(escape_ref), // 17: lock escapes in catch handler!
            Instruction::Return,                   // 20
        ];
        let exception_table = vec![
            ExceptionTableEntry {
                range_pc: 8..13,
                handler_pc: 10,
                catch_type: 0,
            },
            ExceptionTableEntry {
                range_pc: 4..15,
                handler_pc: 15,
                catch_type: 0,
            },
        ];
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 4,
                code,
                exception_table,
                attributes: Vec::new(),
            }],
        };
        let cf = ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool: cp,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };

        let plan = analyze_escape(
            CompileTarget::Native(isa.as_ref()),
            &TestAllocProvider,
            &inline_plan,
            &cf,
            &cf.methods[0],
            0x1000,
        );
        // Because `lock` escapes in the outer catch handler at BCI 17, neither the `monitorenter`
        // at BCI 7 nor the `monitorexit` at BCI 12 may be elided.
        assert!(plan.no_escape_allocs.is_empty());
        assert!(plan.no_escape_lock_sites.is_empty());
    }
}
