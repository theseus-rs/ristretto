//! Single-pass JVM stack-bytecode to compact 3-address Register-VM IR compiler.
//!
//! Performs abstract stack-height/category verification, virtual-stack copy elimination,
//! destination forwarding, constant folding, and loop superinstruction fusion while preserving
//! exact canonical frame materialization at every sync point.

mod cfg;
mod ops;

use super::ir::{
    InvokeOpKind, MAX_REGISTERS, RegCallSite, RegIndySite, RegLookupSwitch, RegOp, RegProfile,
    RegProgram, RegReturnKind, RegTableSwitch, ReturnNarrow, SyncEntry, SyncSlot,
};
use cfg::{
    PendingLookupSwitch, PendingPatch, PendingTableSwitch, SlotCat, StackCats, VReg, VSlot,
    analyze_cfg, branch_target_for_offset, compute_param_local_slots, iload_local, local_load_info,
    local_store_index, lookup_method_return_kind, lookup_method_sig, return_narrow_for,
};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::{Instruction, LookupSwitch, TableSwitch};
use ristretto_classloader::Method;
use std::sync::Arc;

#[derive(Clone, Copy)]
struct StepOutcome {
    next_idx: usize,
    reset_canonical: bool,
}

impl StepOutcome {
    const fn advance(next_idx: usize) -> Self {
        Self {
            next_idx,
            reset_canonical: false,
        }
    }

    const fn reset(next_idx: usize) -> Self {
        Self {
            next_idx,
            reset_canonical: true,
        }
    }
}

enum FusionStep {
    NotMatched,
    Handled(StepOutcome),
}

struct Lowerer<'a> {
    class_file: &'a ClassFile<'static>,
    method: &'a Method,
    freeze_final_fields: bool,
    max_locals: u8,
    num_regs: u8,
    ops: Vec<RegOp>,
    sync_entries: Vec<SyncEntry>,
    sync_slots: Vec<SyncSlot>,
    const_i64: Vec<i64>,
    const_f64: Vec<f64>,
    call_sites: Vec<RegCallSite>,
    indy_sites: Vec<RegIndySite>,
    call_arg_regs: Vec<u8>,
    patches: Vec<PendingPatch>,
    pending_tables: Vec<PendingTableSwitch>,
    pending_lookups: Vec<PendingLookupSwitch>,
    vstack: Vec<VSlot>,
}

impl Lowerer<'_> {
    fn stack_reg(&self, depth: usize) -> Option<u8> {
        let r = usize::from(self.max_locals) + depth;
        if r < usize::from(self.num_regs) {
            u8::try_from(r).ok()
        } else {
            None
        }
    }

    fn push_sync(&mut self, jvm_idx: usize) -> SyncEntry {
        let slot_start = u32::try_from(self.sync_slots.len()).unwrap_or(u32::MAX);
        for slot in &self.vstack {
            let ss = match slot.vreg {
                VReg::Reg(r) => SyncSlot::Reg(r),
                VReg::ConstI32(v) => SyncSlot::ConstI32(v),
            };
            self.sync_slots.push(ss);
        }
        SyncEntry {
            jvm_idx: u32::try_from(jvm_idx).unwrap_or(u32::MAX),
            slot_start,
            slot_len: u16::try_from(self.vstack.len()).unwrap_or(u16::MAX),
        }
    }

    fn emit(&mut self, op: RegOp, jvm_idx: usize) -> usize {
        let sync = self.push_sync(jvm_idx);
        let op_idx = self.ops.len();
        self.ops.push(op);
        self.sync_entries.push(sync);
        op_idx
    }

    fn emit_with_sync(&mut self, op: RegOp, sync: SyncEntry) -> usize {
        let op_idx = self.ops.len();
        self.ops.push(op);
        self.sync_entries.push(sync);
        op_idx
    }

    /// Ensures any live virtual stack slot currently aliasing local `local_reg` is copied into its
    /// canonical stack register BEFORE `local_reg` is overwritten.
    fn flush_local_aliases(&mut self, local_reg: u8, sync: SyncEntry) -> Option<()> {
        for depth in 0..self.vstack.len() {
            if let Some(slot) = self.vstack.get(depth)
                && slot.vreg == VReg::Reg(local_reg)
            {
                let dst = self.stack_reg(depth)?;
                if dst != local_reg {
                    self.emit_with_sync(
                        RegOp::Mov {
                            dst,
                            src: local_reg,
                        },
                        sync,
                    );
                }
                if let Some(slot_mut) = self.vstack.get_mut(depth) {
                    slot_mut.vreg = VReg::Reg(dst);
                }
            }
        }
        Some(())
    }

    /// Materializes every live virtual stack slot into its canonical stack register
    /// `max_locals + depth` using a parallel-copy schedule (topological order + single-scratch
    /// cycle breaking), stamping each emitted move with `sync` so yields or faults before the
    /// instruction observe the exact pre-instruction JVM operand stack.
    fn materialize_all_with_sync(&mut self, sync: SyncEntry) -> Option<()> {
        let len = self.vstack.len();
        let mut pending: Vec<(u8, VReg)> = Vec::new();
        for depth in 0..len {
            let dst = self.stack_reg(depth)?;
            let src = self.vstack.get(depth)?.vreg;
            if src != VReg::Reg(dst) {
                pending.push((dst, src));
            }
        }
        let scratch = self.num_regs.checked_sub(1)?;
        while !pending.is_empty() {
            // Find any pending copy whose destination register is not read by any other pending copy.
            let ready_idx = pending.iter().position(|&(dst, _)| {
                !pending
                    .iter()
                    .any(|&(other_dst, other_src)| other_dst != dst && other_src == VReg::Reg(dst))
            });
            if let Some(i) = ready_idx {
                let (dst, src) = pending.swap_remove(i);
                match src {
                    VReg::Reg(src_reg) => {
                        self.emit_with_sync(RegOp::Mov { dst, src: src_reg }, sync);
                    }
                    VReg::ConstI32(val) => {
                        self.emit_with_sync(RegOp::LoadI32 { dst, val }, sync);
                    }
                }
            } else {
                // Every remaining pending copy lies on a pure register cycle (e.g. `s0 <-> s1` or
                // `s0 <- s2 <- s1 <- s0`). Break one cycle via `scratch`!
                let (cycle_dst, _) = *pending.first()?;
                self.emit_with_sync(
                    RegOp::Mov {
                        dst: scratch,
                        src: cycle_dst,
                    },
                    sync,
                );
                for (_, src) in &mut pending {
                    if *src == VReg::Reg(cycle_dst) {
                        *src = VReg::Reg(scratch);
                    }
                }
            }
        }
        for depth in 0..len {
            let dst = self.stack_reg(depth)?;
            if let Some(slot_mut) = self.vstack.get_mut(depth) {
                slot_mut.vreg = VReg::Reg(dst);
            }
        }
        Some(())
    }

    fn materialize_all(&mut self, jvm_idx: usize) -> Option<()> {
        let sync = self.push_sync(jvm_idx);
        self.materialize_all_with_sync(sync)
    }

    /// Materializes a single `VReg` into a concrete register (using `hint_depth` stack register if
    /// it was a deferred `ConstI32`).
    fn ensure_reg(&mut self, vreg: VReg, hint_depth: usize, sync: SyncEntry) -> Option<u8> {
        match vreg {
            VReg::Reg(r) => Some(r),
            VReg::ConstI32(val) => {
                let dst = self.stack_reg(hint_depth)?;
                self.emit_with_sync(RegOp::LoadI32 { dst, val }, sync);
                Some(dst)
            }
        }
    }

    fn intern_i64(&mut self, val: i64) -> Option<u16> {
        if let Some(pos) = self.const_i64.iter().position(|&v| v == val) {
            return u16::try_from(pos).ok();
        }
        let idx = u16::try_from(self.const_i64.len()).ok()?;
        self.const_i64.push(val);
        Some(idx)
    }

    fn intern_f64(&mut self, val: f64) -> Option<u16> {
        let bits = val.to_bits();
        if let Some(pos) = self.const_f64.iter().position(|v| v.to_bits() == bits) {
            return u16::try_from(pos).ok();
        }
        let idx = u16::try_from(self.const_f64.len()).ok()?;
        self.const_f64.push(val);
        Some(idx)
    }

    /// Checks whether the next instruction is a pure local store (`*store L`) that is NOT a block
    /// leader, so a pure synchronous producer can write directly to `r[L]`.
    fn peek_forward_store(&self, idx: usize, is_leader: &[bool]) -> Option<u8> {
        let next_idx = idx + 1;
        if *is_leader.get(next_idx)? {
            return None;
        }
        let next_ins = self.method.code().get(next_idx)?;
        let dst = local_store_index(next_ins)?;
        (dst < self.max_locals).then_some(dst)
    }

    fn try_lower_iinc_fusion(
        &mut self,
        ins: &Instruction,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<FusionStep> {
        let Some((inc_reg, delta)) = (match *ins {
            Instruction::Iinc(r, d) => Some((r, i16::from(d))),
            Instruction::Iinc_w(r, d) => u8::try_from(r).ok().map(|r| (r, d)),
            _ => None,
        }) else {
            return Some(FusionStep::NotMatched);
        };
        if inc_reg >= self.max_locals {
            return Some(FusionStep::NotMatched);
        }
        if let FusionStep::Handled(step) =
            self.try_lower_iinc_goto(inc_reg, delta, idx, is_leader)?
        {
            return Some(FusionStep::Handled(step));
        }
        self.try_lower_iinc_cmp(inc_reg, delta, idx, is_leader)
    }

    fn try_lower_iinc_goto(
        &mut self,
        inc_reg: u8,
        delta: i16,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<FusionStep> {
        let code = self.method.code();
        // Pattern 1: `iinc reg, delta; goto target` (standard Java `for` loop backedge!)
        if let Some(next_ins) = code.get(idx + 1)
            && !*is_leader.get(idx + 1).unwrap_or(&true)
            && let Some(rel) = match *next_ins {
                Instruction::Goto(off) => Some(i32::from(off)),
                Instruction::Goto_w(off) => Some(off),
                _ => None,
            }
            && let Some(target_jvm) = branch_target_for_offset(self.method, idx + 1, rel)
        {
            let sync = self.push_sync(idx);
            self.flush_local_aliases(inc_reg, sync)?;
            self.materialize_all_with_sync(sync)?;
            let op_idx = self.emit_with_sync(
                RegOp::IincGoto {
                    reg: inc_reg,
                    delta,
                    target: 0,
                },
                sync,
            );
            self.patches.push(PendingPatch {
                op_idx,
                target_jvm_idx: target_jvm,
            });
            return Some(FusionStep::Handled(StepOutcome::reset(idx + 2)));
        }
        Some(FusionStep::NotMatched)
    }

    fn try_lower_iinc_cmp(
        &mut self,
        inc_reg: u8,
        delta: i16,
        idx: usize,
        is_leader: &[bool],
    ) -> Option<FusionStep> {
        let code = self.method.code();
        let n = code.len();
        // Pattern 2: `iinc reg, delta; iload reg; iload rhs; if_icmp{lt,le,gt,ge,ne} target`
        if idx + 3 < n
            && !*is_leader.get(idx + 1).unwrap_or(&true)
            && !*is_leader.get(idx + 2).unwrap_or(&true)
            && !*is_leader.get(idx + 3).unwrap_or(&true)
            && iload_local(code.get(idx + 1)?) == Some(inc_reg)
            && let Some(rhs_reg) = iload_local(code.get(idx + 2)?)
            && rhs_reg < self.max_locals
            && rhs_reg != inc_reg
            && let Some((fused_op, rel)) = match *code.get(idx + 3)? {
                Instruction::If_icmplt(off) => Some((
                    RegOp::IincIfIcmplt {
                        reg: inc_reg,
                        delta,
                        rhs: rhs_reg,
                        target: 0,
                    },
                    i32::from(off),
                )),
                Instruction::If_icmple(off) => Some((
                    RegOp::IincIfIcmple {
                        reg: inc_reg,
                        delta,
                        rhs: rhs_reg,
                        target: 0,
                    },
                    i32::from(off),
                )),
                Instruction::If_icmpgt(off) => Some((
                    RegOp::IincIfIcmpgt {
                        reg: inc_reg,
                        delta,
                        rhs: rhs_reg,
                        target: 0,
                    },
                    i32::from(off),
                )),
                Instruction::If_icmpge(off) => Some((
                    RegOp::IincIfIcmpge {
                        reg: inc_reg,
                        delta,
                        rhs: rhs_reg,
                        target: 0,
                    },
                    i32::from(off),
                )),
                Instruction::If_icmpne(off) => Some((
                    RegOp::IincIfIcmpne {
                        reg: inc_reg,
                        delta,
                        rhs: rhs_reg,
                        target: 0,
                    },
                    i32::from(off),
                )),
                _ => None,
            }
            && let Some(target_jvm) = branch_target_for_offset(self.method, idx + 3, rel)
        {
            let sync = self.push_sync(idx);
            self.flush_local_aliases(inc_reg, sync)?;
            self.materialize_all_with_sync(sync)?;
            let op_idx = self.emit_with_sync(fused_op, sync);
            self.patches.push(PendingPatch {
                op_idx,
                target_jvm_idx: target_jvm,
            });
            return Some(FusionStep::Handled(StepOutcome::advance(idx + 4)));
        }
        Some(FusionStep::NotMatched)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Central opcode dispatch routes each JVM instruction family to its lowering helper"
    )]
    fn lower_instruction(
        &mut self,
        ins: &Instruction,
        idx: usize,
        is_leader: &[bool],
        narrow: ReturnNarrow,
    ) -> Option<StepOutcome> {
        match ins {
            Instruction::Nop | Instruction::Wide => Some(StepOutcome::advance(idx + 1)),
            Instruction::Iconst_m1
            | Instruction::Iconst_0
            | Instruction::Iconst_1
            | Instruction::Iconst_2
            | Instruction::Iconst_3
            | Instruction::Iconst_4
            | Instruction::Iconst_5
            | Instruction::Bipush(_)
            | Instruction::Sipush(_)
            | Instruction::Aconst_null
            | Instruction::Lconst_0
            | Instruction::Lconst_1
            | Instruction::Fconst_0
            | Instruction::Fconst_1
            | Instruction::Fconst_2
            | Instruction::Dconst_0
            | Instruction::Dconst_1
            | Instruction::Ldc(_)
            | Instruction::Ldc_w(_)
            | Instruction::Ldc2_w(_) => self.lower_const_or_ldc(ins, idx, is_leader),
            Instruction::Pop
            | Instruction::Pop2
            | Instruction::Dup
            | Instruction::Dup_x1
            | Instruction::Dup_x2
            | Instruction::Dup2
            | Instruction::Dup2_x1
            | Instruction::Dup2_x2
            | Instruction::Swap => self.lower_stack_op(ins, idx),
            Instruction::Iadd
            | Instruction::Isub
            | Instruction::Imul
            | Instruction::Idiv
            | Instruction::Irem
            | Instruction::Iand
            | Instruction::Ior
            | Instruction::Ixor
            | Instruction::Ishl
            | Instruction::Ishr
            | Instruction::Iushr
            | Instruction::Ladd
            | Instruction::Lsub
            | Instruction::Lmul
            | Instruction::Ldiv
            | Instruction::Lrem
            | Instruction::Land
            | Instruction::Lor
            | Instruction::Lxor
            | Instruction::Lshl
            | Instruction::Lshr
            | Instruction::Lushr
            | Instruction::Lcmp
            | Instruction::Fadd
            | Instruction::Fsub
            | Instruction::Fmul
            | Instruction::Fdiv
            | Instruction::Frem
            | Instruction::Fcmpl
            | Instruction::Fcmpg
            | Instruction::Dadd
            | Instruction::Dsub
            | Instruction::Dmul
            | Instruction::Ddiv
            | Instruction::Drem
            | Instruction::Dcmpl
            | Instruction::Dcmpg => self.lower_binary_alu(ins, idx, is_leader),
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
            | Instruction::Arraylength => self.lower_unary_alu(ins, idx, is_leader),
            Instruction::Iinc(_, _) | Instruction::Iinc_w(_, _) => self.lower_iinc(ins, idx),
            Instruction::Baload
            | Instruction::Caload
            | Instruction::Saload
            | Instruction::Iaload
            | Instruction::Laload
            | Instruction::Faload
            | Instruction::Daload
            | Instruction::Aaload => self.lower_array_load(ins, idx, is_leader),
            Instruction::Bastore
            | Instruction::Castore
            | Instruction::Sastore
            | Instruction::Iastore
            | Instruction::Lastore
            | Instruction::Fastore
            | Instruction::Dastore
            | Instruction::Aastore => self.lower_array_store(ins, idx),
            Instruction::Getfield(_)
            | Instruction::Putfield(_)
            | Instruction::Getstatic(_)
            | Instruction::Putstatic(_) => self.lower_field_op(ins, idx),
            Instruction::New(_)
            | Instruction::Newarray(_)
            | Instruction::Anewarray(_)
            | Instruction::Checkcast(_)
            | Instruction::Instanceof(_) => self.lower_alloc_or_typecheck(ins, idx),
            Instruction::Goto(_)
            | Instruction::Goto_w(_)
            | Instruction::Ifeq(_)
            | Instruction::Ifne(_)
            | Instruction::Iflt(_)
            | Instruction::Ifge(_)
            | Instruction::Ifgt(_)
            | Instruction::Ifle(_)
            | Instruction::Ifnull(_)
            | Instruction::Ifnonnull(_)
            | Instruction::If_icmpeq(_)
            | Instruction::If_icmpne(_)
            | Instruction::If_icmplt(_)
            | Instruction::If_icmpge(_)
            | Instruction::If_icmpgt(_)
            | Instruction::If_icmple(_)
            | Instruction::If_acmpeq(_)
            | Instruction::If_acmpne(_)
            | Instruction::Tableswitch(_)
            | Instruction::Lookupswitch(_) => self.lower_branch_or_switch(ins, idx),
            Instruction::Invokestatic(_)
            | Instruction::Invokespecial(_)
            | Instruction::Invokevirtual(_)
            | Instruction::Invokeinterface(_, _) => self.lower_invoke(ins, idx),
            Instruction::Return
            | Instruction::Ireturn
            | Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn => self.lower_return(ins, idx, narrow),
            Instruction::Invokedynamic(_)
            | Instruction::Multianewarray(_, _)
            | Instruction::Monitorenter
            | Instruction::Monitorexit
            | Instruction::Athrow => self.lower_fallback_or_monitor(ins, idx),
            _ => None,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Branch and switch lowering covers all conditional, constant-fused, and switch forms"
    )]
    fn lower_branch_or_switch(&mut self, ins: &Instruction, idx: usize) -> Option<StepOutcome> {
        match ins {
            Instruction::Goto(off) => {
                let target_jvm = branch_target_for_offset(self.method, idx, i32::from(*off))?;
                self.materialize_all(idx)?;
                let op_idx = self.emit(RegOp::Goto { target: 0 }, idx);
                self.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                Some(StepOutcome::reset(idx + 1))
            }
            Instruction::Goto_w(off) => {
                let target_jvm = branch_target_for_offset(self.method, idx, *off)?;
                self.materialize_all(idx)?;
                let op_idx = self.emit(RegOp::Goto { target: 0 }, idx);
                self.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                Some(StepOutcome::reset(idx + 1))
            }
            Instruction::Ifeq(off)
            | Instruction::Ifne(off)
            | Instruction::Iflt(off)
            | Instruction::Ifge(off)
            | Instruction::Ifgt(off)
            | Instruction::Ifle(off)
            | Instruction::Ifnull(off)
            | Instruction::Ifnonnull(off) => {
                let target_jvm = branch_target_for_offset(self.method, idx, i32::from(*off))?;
                let sync = self.push_sync(idx);
                let cond = self.vstack.pop()?;
                let cond_depth = self.vstack.len();
                let src = self.ensure_reg(cond.vreg, cond_depth, sync)?;
                // Remaining live stack slots must be canonical on the taken edge.
                self.materialize_all_with_sync(sync)?;
                let op = match ins {
                    Instruction::Ifeq(_) => RegOp::IfEq { src, target: 0 },
                    Instruction::Ifne(_) => RegOp::IfNe { src, target: 0 },
                    Instruction::Iflt(_) => RegOp::IfLt { src, target: 0 },
                    Instruction::Ifge(_) => RegOp::IfGe { src, target: 0 },
                    Instruction::Ifgt(_) => RegOp::IfGt { src, target: 0 },
                    Instruction::Ifle(_) => RegOp::IfLe { src, target: 0 },
                    Instruction::Ifnull(_) => RegOp::IfNull { src, target: 0 },
                    _ => RegOp::IfNonNull { src, target: 0 },
                };
                let op_idx = self.emit_with_sync(op, sync);
                self.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::If_icmpeq(off)
            | Instruction::If_icmpne(off)
            | Instruction::If_icmplt(off)
            | Instruction::If_icmpge(off)
            | Instruction::If_icmpgt(off)
            | Instruction::If_icmple(off)
            | Instruction::If_acmpeq(off)
            | Instruction::If_acmpne(off) => {
                let target_jvm = branch_target_for_offset(self.method, idx, i32::from(*off))?;
                let sync = self.push_sync(idx);
                let rhs = self.vstack.pop()?;
                let lhs = self.vstack.pop()?;
                let base = self.vstack.len();
                let op = match (ins, lhs.vreg, rhs.vreg) {
                    (Instruction::If_icmpeq(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpeqConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmpne(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpneConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmplt(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpltConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmpge(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpgeConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmpgt(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpgtConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    (Instruction::If_icmple(_), VReg::Reg(lr), VReg::ConstI32(imm)) => {
                        RegOp::IfIcmpleConst {
                            lhs: lr,
                            imm,
                            target: 0,
                        }
                    }
                    _ => {
                        let lr = self.ensure_reg(lhs.vreg, base, sync)?;
                        let rr = self.ensure_reg(rhs.vreg, base + 1, sync)?;
                        match ins {
                            Instruction::If_icmpeq(_) => RegOp::IfIcmpeq {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmpne(_) => RegOp::IfIcmpne {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmplt(_) => RegOp::IfIcmplt {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmpge(_) => RegOp::IfIcmpge {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmpgt(_) => RegOp::IfIcmpgt {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_icmple(_) => RegOp::IfIcmple {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            Instruction::If_acmpeq(_) => RegOp::IfAcmpeq {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                            _ => RegOp::IfAcmpne {
                                lhs: lr,
                                rhs: rr,
                                target: 0,
                            },
                        }
                    }
                };
                self.materialize_all_with_sync(sync)?;
                let op_idx = self.emit_with_sync(op, sync);
                self.patches.push(PendingPatch {
                    op_idx,
                    target_jvm_idx: target_jvm,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Tableswitch(ts) => {
                let TableSwitch {
                    default,
                    low,
                    high,
                    offsets,
                } = ts.as_ref();
                let sync = self.push_sync(idx);
                let cond = self.vstack.pop()?;
                let base = self.vstack.len();
                let src = self.ensure_reg(cond.vreg, base, sync)?;
                self.materialize_all_with_sync(sync)?;
                let default_jvm_idx = branch_target_for_offset(self.method, idx, *default)?;
                let mut target_jvm_indices = Vec::with_capacity(offsets.len());
                for &off in offsets {
                    target_jvm_indices.push(branch_target_for_offset(self.method, idx, off)?);
                }
                let table_idx = u16::try_from(self.pending_tables.len()).ok()?;
                self.pending_tables.push(PendingTableSwitch {
                    low: *low,
                    high: *high,
                    default_jvm_idx,
                    target_jvm_indices,
                });
                self.emit_with_sync(RegOp::TableSwitch { src, table_idx }, sync);
                Some(StepOutcome::reset(idx + 1))
            }
            Instruction::Lookupswitch(ls) => {
                let LookupSwitch { default, pairs } = ls.as_ref();
                let sync = self.push_sync(idx);
                let cond = self.vstack.pop()?;
                let base = self.vstack.len();
                let src = self.ensure_reg(cond.vreg, base, sync)?;
                self.materialize_all_with_sync(sync)?;
                let default_jvm_idx = branch_target_for_offset(self.method, idx, *default)?;
                let mut resolved_pairs = Vec::with_capacity(pairs.len());
                for (&key, &off) in pairs {
                    resolved_pairs.push((key, branch_target_for_offset(self.method, idx, off)?));
                }
                let table_idx = u16::try_from(self.pending_lookups.len()).ok()?;
                self.pending_lookups.push(PendingLookupSwitch {
                    default_jvm_idx,
                    pairs: resolved_pairs,
                });
                self.emit_with_sync(RegOp::LookupSwitch { src, table_idx }, sync);
                Some(StepOutcome::reset(idx + 1))
            }
            _ => None,
        }
    }

    fn lower_invoke(&mut self, ins: &Instruction, idx: usize) -> Option<StepOutcome> {
        let (kind, cp, has_receiver) = match ins {
            Instruction::Invokestatic(cp) => (InvokeOpKind::Static, *cp, false),
            Instruction::Invokespecial(cp) => (InvokeOpKind::Special, *cp, true),
            Instruction::Invokevirtual(cp) => (InvokeOpKind::Virtual, *cp, true),
            Instruction::Invokeinterface(cp, _) => (InvokeOpKind::Interface, *cp, true),
            _ => return None,
        };
        let (argc, ret_cat) = lookup_method_sig(self.class_file, cp, has_receiver)?;
        let return_kind = lookup_method_return_kind(self.class_file, cp)?;
        // Materialize all live stack slots (including call arguments) to canonical regs so
        // cold async fallback or StackOverflowError sees an exact operand stack!
        self.materialize_all(idx)?;
        let sync = self.push_sync(idx);
        let arg_start = u32::try_from(self.call_arg_regs.len()).ok()?;
        let stack_arg_base = self.vstack.len().checked_sub(argc)?;
        for slot in self.vstack.drain(stack_arg_base..) {
            let VReg::Reg(r) = slot.vreg else {
                return None;
            };
            self.call_arg_regs.push(r);
        }
        let dst = if let Some(cat) = ret_cat {
            let d = self.stack_reg(self.vstack.len())?;
            self.vstack.push(VSlot {
                vreg: VReg::Reg(d),
                cat,
            });
            Some(d)
        } else {
            None
        };
        let site_idx = u16::try_from(self.call_sites.len()).ok()?;
        self.call_sites.push(RegCallSite {
            arg_start,
            arg_len: u16::try_from(argc).ok()?,
            dst,
            jvm_idx: u32::try_from(idx).ok()?,
            profile_idx: site_idx,
            has_return: ret_cat.is_some(),
            return_kind,
        });
        self.emit_with_sync(
            RegOp::Invoke {
                kind,
                cp,
                site: site_idx,
            },
            sync,
        );
        Some(StepOutcome::advance(idx + 1))
    }

    fn lower_return(
        &mut self,
        ins: &Instruction,
        idx: usize,
        narrow: ReturnNarrow,
    ) -> Option<StepOutcome> {
        match ins {
            Instruction::Return => {
                if self.freeze_final_fields {
                    self.emit(RegOp::ReturnVoidFreeze, idx);
                } else {
                    self.emit(RegOp::ReturnVoid, idx);
                }
            }
            Instruction::Ireturn => {
                let sync = self.push_sync(idx);
                let v = self.vstack.pop()?;
                let base = self.vstack.len();
                let src = self.ensure_reg(v.vreg, base, sync)?;
                self.emit_with_sync(RegOp::ReturnVal { src, narrow }, sync);
            }
            Instruction::Lreturn
            | Instruction::Freturn
            | Instruction::Dreturn
            | Instruction::Areturn => {
                let sync = self.push_sync(idx);
                let v = self.vstack.pop()?;
                let base = self.vstack.len();
                let src = self.ensure_reg(v.vreg, base, sync)?;
                self.emit_with_sync(
                    RegOp::ReturnVal {
                        src,
                        narrow: ReturnNarrow::None,
                    },
                    sync,
                );
            }
            _ => return None,
        }
        Some(StepOutcome::reset(idx + 1))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles invokedynamic fast-path lowering alongside monitor and rare async opcodes"
    )]
    fn lower_fallback_or_monitor(&mut self, ins: &Instruction, idx: usize) -> Option<StepOutcome> {
        // --- Rare/async opcodes delegate cleanly via canonical `Fallback` ---
        match ins {
            Instruction::Invokedynamic(cp) => {
                let (argc, ret_cat) = lookup_method_sig(self.class_file, *cp, false)?;
                self.materialize_all(idx)?;
                let jvm_idx = u32::try_from(idx).ok()?;
                if argc == 0
                    && let Some(cat) = ret_cat
                {
                    let d = self.stack_reg(self.vstack.len())?;
                    self.emit(RegOp::IndyConstFast { dst: d, jvm_idx }, idx);
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat,
                    });
                } else if argc > 0
                    && ret_cat == Some(SlotCat::Cat1)
                    && lookup_method_return_kind(self.class_file, *cp)
                        == Some(RegReturnKind::Object)
                    && let Ok(site_idx) = u16::try_from(self.indy_sites.len())
                    && let Ok(arg_start) = u32::try_from(self.call_arg_regs.len())
                    && let Ok(arg_len) = u16::try_from(argc)
                    && let Some(bci) = self
                        .method
                        .instruction_offset(idx)
                        .and_then(|off| u32::try_from(off).ok())
                {
                    let sync = self.push_sync(idx);
                    let stack_arg_base = self.vstack.len().checked_sub(argc)?;
                    for slot in self.vstack.drain(stack_arg_base..) {
                        let VReg::Reg(r) = slot.vreg else {
                            return None;
                        };
                        self.call_arg_regs.push(r);
                    }
                    let d = self.stack_reg(self.vstack.len())?;
                    self.vstack.push(VSlot {
                        vreg: VReg::Reg(d),
                        cat: SlotCat::Cat1,
                    });
                    self.indy_sites.push(RegIndySite {
                        arg_start,
                        arg_len,
                        dst: d,
                        jvm_idx,
                        bci,
                    });
                    self.emit_with_sync(RegOp::IndyConstructFast { site: site_idx }, sync);
                } else {
                    self.emit(RegOp::Fallback { jvm_idx }, idx);
                    let new_len = self.vstack.len().checked_sub(argc)?;
                    self.vstack.truncate(new_len);
                    if let Some(cat) = ret_cat {
                        let d = self.stack_reg(self.vstack.len())?;
                        self.vstack.push(VSlot {
                            vreg: VReg::Reg(d),
                            cat,
                        });
                    }
                }
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Multianewarray(_, dims) => {
                self.materialize_all(idx)?;
                self.emit(
                    RegOp::Fallback {
                        jvm_idx: u32::try_from(idx).ok()?,
                    },
                    idx,
                );
                let new_len = self.vstack.len().checked_sub(usize::from(*dims))?;
                self.vstack.truncate(new_len);
                let d = self.stack_reg(self.vstack.len())?;
                self.vstack.push(VSlot {
                    vreg: VReg::Reg(d),
                    cat: SlotCat::Cat1,
                });
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Monitorenter => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let top = self.vstack.pop()?;
                let VReg::Reg(obj) = top.vreg else {
                    return None;
                };
                self.emit_with_sync(RegOp::MonitorEnter { obj }, sync);
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Monitorexit => {
                self.materialize_all(idx)?;
                let sync = self.push_sync(idx);
                let top = self.vstack.pop()?;
                let VReg::Reg(obj) = top.vreg else {
                    return None;
                };
                self.emit_with_sync(RegOp::MonitorExit { obj }, sync);
                Some(StepOutcome::advance(idx + 1))
            }
            Instruction::Athrow => {
                self.materialize_all(idx)?;
                self.emit(
                    RegOp::Fallback {
                        jvm_idx: u32::try_from(idx).ok()?,
                    },
                    idx,
                );
                let _ = self.vstack.pop()?;
                Some(StepOutcome::reset(idx + 1))
            }
            _ => None,
        }
    }
}

/// Lowers `method` into a compact 3-address [`RegProgram`], or returns `None` if the method uses
/// legacy `jsr`/`ret` subroutines, exceeds 248 registers, or cannot be statically verified.
pub(crate) fn lower_method(
    class_file: &ClassFile<'static>,
    method: &Method,
) -> Option<Arc<RegProgram>> {
    lower_method_with_freeze(class_file, method, false)
}

#[expect(
    clippy::too_many_lines,
    reason = "Single-pass bytecode-to-register lowerer orchestrates CFG, lowering, and target patching"
)]
pub(crate) fn lower_method_with_freeze(
    class_file: &ClassFile<'static>,
    method: &Method,
    freeze_final_fields: bool,
) -> Option<Arc<RegProgram>> {
    let code = method.code();
    // Reserve +1 scratch register at the top of the register window for rare dup/swap cycles.
    let total_regs = method.max_locals() + method.max_stack() + 1;
    if total_regs > MAX_REGISTERS || method.max_locals() > 240 {
        return None;
    }
    let cfg = analyze_cfg(class_file, method)?;
    let max_locals = u8::try_from(method.max_locals()).ok()?;
    let num_regs = u8::try_from(total_regs).ok()?;
    let param_local_slots = compute_param_local_slots(method)?;
    let narrow = return_narrow_for(method);

    let mut l = Lowerer {
        class_file,
        method,
        freeze_final_fields,
        max_locals,
        num_regs,
        ops: Vec::with_capacity(code.len()),
        sync_entries: Vec::with_capacity(code.len()),
        sync_slots: Vec::with_capacity(code.len() * 2),
        const_i64: Vec::new(),
        const_f64: Vec::new(),
        call_sites: Vec::new(),
        indy_sites: Vec::new(),
        call_arg_regs: Vec::new(),
        patches: Vec::new(),
        pending_tables: Vec::new(),
        pending_lookups: Vec::new(),
        vstack: Vec::with_capacity(method.max_stack()),
    };

    let n = code.len();
    let mut jvm_to_reg_pc = vec![u32::MAX; n];
    let mut jvm_entry_sp = vec![0u16; n];
    let mut idx = 0usize;
    let mut need_canonical_reset = true;

    while idx < n {
        let entry_cats = cfg
            .entry_cats
            .get(idx)
            .copied()
            .unwrap_or(StackCats::UNVISITED);
        if !entry_cats.is_visited() {
            idx += 1;
            need_canonical_reset = true;
            continue;
        }

        let is_leader = *cfg.is_leader.get(idx).unwrap_or(&false);
        if is_leader && !need_canonical_reset {
            // Fallthrough into a block leader: materialize virtual stack to canonical registers.
            l.materialize_all(idx)?;
        }
        if is_leader || need_canonical_reset {
            l.vstack.clear();
            for depth in 0..entry_cats.len() {
                let r = l.stack_reg(depth)?;
                l.vstack.push(VSlot {
                    vreg: VReg::Reg(r),
                    cat: entry_cats.get(depth),
                });
            }
            need_canonical_reset = false;
        }

        // Record entry PC if stack is already canonical at this instruction boundary.
        let is_canonical = l
            .vstack
            .iter()
            .enumerate()
            .all(|(d, s)| l.stack_reg(d).is_some_and(|r| s.vreg == VReg::Reg(r)));
        if is_canonical {
            if let Some(slot) = jvm_to_reg_pc.get_mut(idx) {
                *slot = u32::try_from(l.ops.len()).ok()?;
            }
            if let Some(sp_slot) = jvm_entry_sp.get_mut(idx) {
                *sp_slot = u16::try_from(l.vstack.len()).ok()?;
            }
        }

        let ins = code.get(idx)?;

        // --- Peephole superinstruction fusion for `iinc` ---
        if let FusionStep::Handled(step) = l.try_lower_iinc_fusion(ins, idx, &cfg.is_leader)? {
            idx = step.next_idx;
            need_canonical_reset = step.reset_canonical;
            continue;
        }

        // --- Zero-cost virtual local loads ---
        if let Some((loc, cat)) = local_load_info(ins) {
            let loc_u8 = u8::try_from(loc).ok()?;
            if loc_u8 >= max_locals {
                return None;
            }
            l.vstack.push(VSlot {
                vreg: VReg::Reg(loc_u8),
                cat,
            });
            idx += 1;
            continue;
        }

        // --- Local stores ---
        if let Some(dst_loc) = local_store_index(ins) {
            if dst_loc >= max_locals {
                return None;
            }
            let sync = l.push_sync(idx);
            let src = l.vstack.pop()?;
            l.flush_local_aliases(dst_loc, sync)?;
            match src.vreg {
                VReg::Reg(r) if r == dst_loc => {}
                VReg::Reg(r) => {
                    l.emit_with_sync(
                        RegOp::Mov {
                            dst: dst_loc,
                            src: r,
                        },
                        sync,
                    );
                }
                VReg::ConstI32(val) => {
                    l.emit_with_sync(RegOp::LoadI32 { dst: dst_loc, val }, sync);
                }
            }
            idx += 1;
            continue;
        }

        let step = l.lower_instruction(ins, idx, &cfg.is_leader, narrow)?;
        idx = step.next_idx;
        if step.reset_canonical {
            need_canonical_reset = true;
        }
    }

    // Patch all branch & switch targets from decoded JVM instruction index to lowered `RegOp` PC.
    let resolve_pc = |jvm_idx: usize| -> Option<u32> {
        let &pc = jvm_to_reg_pc.get(jvm_idx)?;
        (pc != u32::MAX).then_some(pc)
    };

    let mut osr_headers: Vec<(u32, u32)> = Vec::new();
    for patch in l.patches {
        let target_pc = resolve_pc(patch.target_jvm_idx)?;
        if (target_pc as usize) <= patch.op_idx
            && cfg
                .entry_cats
                .get(patch.target_jvm_idx)
                .is_some_and(|st| st.is_visited() && st.is_empty())
            && jvm_to_reg_pc.get(patch.target_jvm_idx).copied() == Some(target_pc)
            && let Ok(target_jvm_u32) = u32::try_from(patch.target_jvm_idx)
        {
            osr_headers.push((target_pc, target_jvm_u32));
        }
        let op = l.ops.get_mut(patch.op_idx)?;
        match op {
            RegOp::Goto { target }
            | RegOp::IfEq { target, .. }
            | RegOp::IfNe { target, .. }
            | RegOp::IfLt { target, .. }
            | RegOp::IfGe { target, .. }
            | RegOp::IfGt { target, .. }
            | RegOp::IfLe { target, .. }
            | RegOp::IfNull { target, .. }
            | RegOp::IfNonNull { target, .. }
            | RegOp::IfIcmpeq { target, .. }
            | RegOp::IfIcmpne { target, .. }
            | RegOp::IfIcmplt { target, .. }
            | RegOp::IfIcmpge { target, .. }
            | RegOp::IfIcmpgt { target, .. }
            | RegOp::IfIcmple { target, .. }
            | RegOp::IfAcmpeq { target, .. }
            | RegOp::IfAcmpne { target, .. }
            | RegOp::IfIcmpeqConst { target, .. }
            | RegOp::IfIcmpneConst { target, .. }
            | RegOp::IfIcmpltConst { target, .. }
            | RegOp::IfIcmpgeConst { target, .. }
            | RegOp::IfIcmpgtConst { target, .. }
            | RegOp::IfIcmpleConst { target, .. }
            | RegOp::IincIfIcmplt { target, .. }
            | RegOp::IincIfIcmple { target, .. }
            | RegOp::IincIfIcmpgt { target, .. }
            | RegOp::IincIfIcmpge { target, .. }
            | RegOp::IincIfIcmpne { target, .. }
            | RegOp::IincGoto { target, .. } => {
                *target = target_pc;
            }
            _ => return None,
        }
    }

    let mut table_switches = Vec::with_capacity(l.pending_tables.len());
    for pt in l.pending_tables {
        let default_target = resolve_pc(pt.default_jvm_idx)?;
        let mut targets = Vec::with_capacity(pt.target_jvm_indices.len());
        for t in pt.target_jvm_indices {
            targets.push(resolve_pc(t)?);
        }
        table_switches.push(RegTableSwitch {
            low: pt.low,
            high: pt.high,
            default_target,
            targets: targets.into_boxed_slice(),
        });
    }

    let mut lookup_switches = Vec::with_capacity(l.pending_lookups.len());
    for pl in l.pending_lookups {
        let default_target = resolve_pc(pl.default_jvm_idx)?;
        let mut pairs = Vec::with_capacity(pl.pairs.len());
        for (k, t) in pl.pairs {
            pairs.push((k, resolve_pc(t)?));
        }
        // `RegOp::LookupSwitch` dispatches via `binary_search_by_key`; reject unsorted tables
        // from unverified/synthetic bytecode so execution falls back to `fast_dispatch`.
        if pairs
            .windows(2)
            .any(|w| matches!(w, [(a, _), (b, _)] if a >= b))
        {
            return None;
        }
        lookup_switches.push(RegLookupSwitch {
            default_target,
            pairs: pairs.into_boxed_slice(),
        });
    }

    osr_headers.sort_unstable();
    osr_headers.dedup_by_key(|entry| entry.0);
    let call_site_count = l.call_sites.len();
    Some(Arc::new(RegProgram {
        ops: l.ops.into_boxed_slice(),
        max_locals: u16::from(max_locals),
        num_regs: u16::from(num_regs),
        param_local_slots,
        has_loop: cfg.has_loop,
        const_i64: l.const_i64.into_boxed_slice(),
        const_f64: l.const_f64.into_boxed_slice(),
        table_switches: table_switches.into_boxed_slice(),
        lookup_switches: lookup_switches.into_boxed_slice(),
        call_sites: l.call_sites.into_boxed_slice(),
        indy_sites: l.indy_sites.into_boxed_slice(),
        call_arg_regs: l.call_arg_regs.into_boxed_slice(),
        sync_entries: l.sync_entries.into_boxed_slice(),
        sync_slots: l.sync_slots.into_boxed_slice(),
        jvm_to_reg_pc: jvm_to_reg_pc.into_boxed_slice(),
        jvm_entry_sp: jvm_entry_sp.into_boxed_slice(),
        osr_headers: osr_headers.into_boxed_slice(),
        profile: RegProfile::new(call_site_count),
    }))
}
