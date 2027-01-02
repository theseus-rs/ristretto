//! Cranelift CLIF-to-[`MipsVCode`] lowering pass for `PlayStation` 2 (MIPS32 O32 LE / R5900).
//!
//! Splits 64-bit CLIF values (`I64`, `F64`) into little-endian `(lo, hi)` 32-bit `VReg` pairs,
//! lowers all floating-point operations to pure soft-float `MipsBuiltin` calls (zero COP1/FPU
//! emission), lowers 64-bit atomics to coherent `portable_atomic::AtomicU64` builtins, and splits
//! critical edges for [`regalloc2`] compliance.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "CLIF-to-MIPS32 lowering manipulates dense indexed IR tables and exact integer bit widths"
)]

use super::regs::{Gpr, INT_ARG_REGS};
use super::softfloat::{MipsAtomicRmwCode, MipsBuiltin, SoftFloatCc};
use super::vcode::{
    Alu32BinOp, Alu32ImmOp, Alu32UnOp, AtomicRmwKind, BlockInfo, CallTargetKind, IntCmpKind,
    LoadKind32, MipsInst, MipsVCode, Shift64Kind, StackSlotInfo, StoreKind32,
};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::arena::SELF_CALL_NAMESPACE;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift::codegen::ir::{
    self, ArgumentExtension, AtomicRmwOp, BlockArg, BlockCall, ExternalName, Function,
    InstructionData, Opcode, Type, ValueDef, types,
};
use regalloc2::{Block as RaBlock, Operand, PReg, VReg};

/// 32-bit or 64-bit virtual register representation of a CLIF [`ir::Value`].
#[derive(Clone, Copy, Debug)]
enum ValRegs {
    Single(VReg),
    Pair(VReg, VReg),
}

impl ValRegs {
    #[inline]
    fn single(self) -> Result<VReg> {
        match self {
            Self::Single(v) => Ok(v),
            Self::Pair(_, _) => Err(InternalError("mips backend: expected 32-bit value".into())),
        }
    }

    #[inline]
    const fn low_word(self) -> VReg {
        match self {
            Self::Single(v) | Self::Pair(v, _) => v,
        }
    }

    #[inline]
    fn pair(self) -> Result<(VReg, VReg)> {
        match self {
            Self::Pair(lo, hi) => Ok((lo, hi)),
            Self::Single(_) => Err(InternalError(
                "mips backend: expected 64-bit value pair".into(),
            )),
        }
    }

    #[inline]
    fn push_into(self, out: &mut Vec<VReg>) {
        match self {
            Self::Single(v) => out.push(v),
            Self::Pair(lo, hi) => {
                out.push(lo);
                out.push(hi);
            }
        }
    }
}

#[inline]
fn validate_mips_type(ty: Type) -> Result<()> {
    match ty {
        types::I8 | types::I16 | types::I32 | types::I64 | types::F32 | types::F64 => Ok(()),
        _ => Err(InternalError(format!(
            "mips backend: unsupported CLIF type {ty}"
        ))),
    }
}

#[inline]
fn is_64bit_type(ty: Type) -> bool {
    matches!(ty, types::I64 | types::F64)
}

const fn map_int_cc(cc: IntCC) -> IntCmpKind {
    match cc {
        IntCC::Equal => IntCmpKind::Eq,
        IntCC::NotEqual => IntCmpKind::Ne,
        IntCC::SignedLessThan => IntCmpKind::Slt,
        IntCC::SignedLessThanOrEqual => IntCmpKind::Sle,
        IntCC::SignedGreaterThan => IntCmpKind::Sgt,
        IntCC::SignedGreaterThanOrEqual => IntCmpKind::Sge,
        IntCC::UnsignedLessThan => IntCmpKind::Ult,
        IntCC::UnsignedLessThanOrEqual => IntCmpKind::Ule,
        IntCC::UnsignedGreaterThan => IntCmpKind::Ugt,
        IntCC::UnsignedGreaterThanOrEqual => IntCmpKind::Uge,
    }
}

const fn map_float_cc(cc: FloatCC) -> SoftFloatCc {
    match cc {
        FloatCC::Equal => SoftFloatCc::Equal,
        FloatCC::NotEqual => SoftFloatCc::NotEqual,
        FloatCC::LessThan => SoftFloatCc::LessThan,
        FloatCC::LessThanOrEqual => SoftFloatCc::LessThanOrEqual,
        FloatCC::GreaterThan => SoftFloatCc::GreaterThan,
        FloatCC::GreaterThanOrEqual => SoftFloatCc::GreaterThanOrEqual,
        FloatCC::Ordered => SoftFloatCc::Ordered,
        FloatCC::Unordered => SoftFloatCc::Unordered,
        FloatCC::UnorderedOrEqual => SoftFloatCc::UnorderedOrEqual,
        FloatCC::UnorderedOrLessThan => SoftFloatCc::UnorderedOrLessThan,
        FloatCC::UnorderedOrLessThanOrEqual => SoftFloatCc::UnorderedOrLessThanOrEqual,
        FloatCC::UnorderedOrGreaterThan => SoftFloatCc::UnorderedOrGreaterThan,
        FloatCC::UnorderedOrGreaterThanOrEqual => SoftFloatCc::UnorderedOrGreaterThanOrEqual,
        FloatCC::OrderedNotEqual => SoftFloatCc::OrderedNotEqual,
    }
}

fn block_call_values(func: &Function, bc: BlockCall) -> Vec<ir::Value> {
    bc.args(&func.dfg.value_lists)
        .filter_map(|arg| match arg {
            BlockArg::Value(v) => Some(v),
            BlockArg::TryCallRet(_) | BlockArg::TryCallExn(_) => None,
        })
        .collect()
}

fn collect_reachable_blocks(func: &Function) -> Vec<ir::Block> {
    let Some(entry) = func.layout.entry_block() else {
        return Vec::new();
    };
    let mut visited = AHashSet::new();
    let mut worklist = vec![entry];
    visited.insert(entry);
    while let Some(blk) = worklist.pop() {
        if let Some(term) = func.layout.last_inst(blk) {
            let mut visit_succ = |bc: BlockCall| {
                let target = bc.block(&func.dfg.value_lists);
                if visited.insert(target) {
                    worklist.push(target);
                }
            };
            match func.dfg.insts[term] {
                InstructionData::Jump { destination, .. } => visit_succ(destination),
                InstructionData::Brif { blocks, .. } => {
                    visit_succ(blocks[0]);
                    visit_succ(blocks[1]);
                }
                InstructionData::BranchTable { table, .. } => {
                    let jt = &func.stencil.dfg.jump_tables[table];
                    visit_succ(jt.default_block());
                    for &bc in jt.as_slice() {
                        visit_succ(bc);
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::with_capacity(visited.len());
    out.push(entry);
    for blk in func.layout.blocks() {
        if blk != entry && visited.contains(&blk) {
            out.push(blk);
        }
    }
    out
}

fn count_value_uses(func: &Function, reachable: &[ir::Block]) -> AHashMap<ir::Value, u32> {
    let mut counts: AHashMap<ir::Value, u32> = AHashMap::with_capacity(func.dfg.num_values());
    let mut bump = |v: ir::Value| {
        let v = func.dfg.resolve_aliases(v);
        *counts.entry(v).or_insert(0) += 1;
    };
    for &blk in reachable {
        for inst in func.layout.block_insts(blk) {
            for &arg in func.dfg.inst_args(inst) {
                bump(arg);
            }
            match func.dfg.insts[inst] {
                InstructionData::Jump { destination, .. } => {
                    for v in block_call_values(func, destination) {
                        bump(v);
                    }
                }
                InstructionData::Brif { blocks, .. } => {
                    for bc in blocks {
                        for v in block_call_values(func, bc) {
                            bump(v);
                        }
                    }
                }
                InstructionData::BranchTable { table, .. } => {
                    let jt = &func.stencil.dfg.jump_tables[table];
                    for v in block_call_values(func, jt.default_block()) {
                        bump(v);
                    }
                    for &bc in jt.as_slice() {
                        for v in block_call_values(func, bc) {
                            bump(v);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    counts
}

struct Lowerer<'a> {
    func: &'a Function,
    vcode: MipsVCode,
    val_regs: AHashMap<ir::Value, ValRegs>,
    blk_map: AHashMap<ir::Block, RaBlock>,
    slot_map: AHashMap<ir::StackSlot, u32>,
    use_counts: AHashMap<ir::Value, u32>,
    fused_insts: AHashSet<ir::Inst>,
    clif_pred_counts: AHashMap<ir::Block, usize>,
    /// `true` when the CLIF entry block has incoming branch edges, requiring a synthetic
    /// once-only pre-entry `RaBlock(0)` for `ArgDef` / `LoadIncomingStackArg`.
    has_pre_entry: bool,
    /// Deferred trampoline blocks created to split critical edges: `(tramp_blk, real_target, args, is_cold)`.
    trampolines: Vec<(RaBlock, RaBlock, Vec<VReg>, bool)>,
}

impl<'a> Lowerer<'a> {
    fn new(func: &'a Function, reachable: &[ir::Block]) -> Result<Self> {
        if func.signature.returns.len() > 1 {
            return Err(InternalError(format!(
                "mips backend: multi-value function return ({}) unsupported",
                func.signature.returns.len()
            )));
        }
        for p in &func.signature.params {
            validate_mips_type(p.value_type)?;
        }
        for r in &func.signature.returns {
            validate_mips_type(r.value_type)?;
        }

        let mut vcode = MipsVCode::new();
        let mut slot_map = AHashMap::with_capacity(func.sized_stack_slots.len());
        for (slot, data) in &func.sized_stack_slots {
            let idx = u32::try_from(vcode.stack_slots.len()).unwrap_or(u32::MAX);
            slot_map.insert(slot, idx);
            vcode.stack_slots.push(StackSlotInfo {
                size: data.size,
                align_shift: data.align_shift,
            });
        }

        let mut clif_pred_counts: AHashMap<ir::Block, usize> =
            AHashMap::with_capacity(reachable.len());
        for &blk in reachable {
            for inst in func.layout.block_insts(blk) {
                for &arg in func.dfg.inst_args(inst) {
                    let v = func.dfg.resolve_aliases(arg);
                    validate_mips_type(func.dfg.value_type(v))?;
                }
                for &res in func.dfg.inst_results(inst) {
                    validate_mips_type(func.dfg.value_type(res))?;
                }
                match func.dfg.insts[inst] {
                    InstructionData::Jump { destination, .. } => {
                        for v in block_call_values(func, destination) {
                            let v = func.dfg.resolve_aliases(v);
                            validate_mips_type(func.dfg.value_type(v))?;
                        }
                    }
                    InstructionData::Brif { blocks, .. } => {
                        for bc in blocks {
                            for v in block_call_values(func, bc) {
                                let v = func.dfg.resolve_aliases(v);
                                validate_mips_type(func.dfg.value_type(v))?;
                            }
                        }
                    }
                    InstructionData::BranchTable { table, .. } => {
                        let jt = &func.stencil.dfg.jump_tables[table];
                        for v in block_call_values(func, jt.default_block()) {
                            let v = func.dfg.resolve_aliases(v);
                            validate_mips_type(func.dfg.value_type(v))?;
                        }
                        for &bc in jt.as_slice() {
                            for v in block_call_values(func, bc) {
                                let v = func.dfg.resolve_aliases(v);
                                validate_mips_type(func.dfg.value_type(v))?;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if let Some(term) = func.layout.last_inst(blk) {
                match func.dfg.insts[term] {
                    InstructionData::Jump { destination, .. } => {
                        *clif_pred_counts
                            .entry(destination.block(&func.dfg.value_lists))
                            .or_insert(0) += 1;
                    }
                    InstructionData::Brif { blocks, .. } => {
                        for bc in blocks {
                            *clif_pred_counts
                                .entry(bc.block(&func.dfg.value_lists))
                                .or_insert(0) += 1;
                        }
                    }
                    InstructionData::BranchTable { table, .. } => {
                        let jt = &func.stencil.dfg.jump_tables[table];
                        let mut uniq = AHashSet::new();
                        uniq.insert(jt.default_block().block(&func.dfg.value_lists));
                        for &bc in jt.as_slice() {
                            uniq.insert(bc.block(&func.dfg.value_lists));
                        }
                        for target in uniq {
                            *clif_pred_counts.entry(target).or_insert(0) += 1;
                        }
                    }
                    _ => {}
                }
            }
        }

        let has_pre_entry = reachable
            .first()
            .is_some_and(|entry| clif_pred_counts.get(entry).copied().unwrap_or(0) > 0);
        if has_pre_entry {
            vcode.blocks.push(BlockInfo {
                inst_start: 0,
                inst_end: 0,
                params: Vec::new(),
                succs: Vec::new(),
                preds: Vec::new(),
                is_cold: false,
            });
            vcode.branch_args.push(Vec::new());
            // Count the synthetic pre-entry -> CLIF entry edge so multi-successor branches back
            // to the CLIF entry block are split as critical edges for `regalloc2`.
            *clif_pred_counts.entry(reachable[0]).or_insert(0) += 1;
        }

        let mut blk_map = AHashMap::with_capacity(reachable.len());
        for &blk in reachable {
            let ra_idx = vcode.blocks.len();
            blk_map.insert(blk, RaBlock::new(ra_idx));
            vcode.blocks.push(BlockInfo {
                inst_start: 0,
                inst_end: 0,
                params: Vec::new(),
                succs: Vec::new(),
                preds: Vec::new(),
                is_cold: func.layout.is_cold(blk),
            });
            vcode.branch_args.push(Vec::new());
        }

        let use_counts = count_value_uses(func, reachable);
        let mut lowerer = Self {
            func,
            vcode,
            val_regs: AHashMap::with_capacity(func.dfg.num_values()),
            blk_map,
            slot_map,
            use_counts,
            fused_insts: AHashSet::new(),
            clif_pred_counts,
            has_pre_entry,
            trampolines: Vec::new(),
        };

        // Pre-allocate VRegs for all block parameters (64-bit params expand to `(lo, hi)`).
        // `RaBlock(0)` never carries `block_params` (forbidden by `regalloc2`); when
        // `has_pre_entry` is true, the CLIF entry block lives at `RaBlock(1)` with normal params.
        for &blk in reachable {
            let ra_idx = lowerer.blk_map[&blk].index();
            let params = func.dfg.block_params(blk);
            let mut ra_params = Vec::with_capacity(params.len() * 2);
            for &val in params {
                let ty = func.dfg.value_type(val);
                validate_mips_type(ty)?;
                let regs = if is_64bit_type(ty) {
                    let (lo, hi) = lowerer.vcode.alloc_vreg_pair();
                    ValRegs::Pair(lo, hi)
                } else {
                    ValRegs::Single(lowerer.vcode.alloc_vreg())
                };
                lowerer.val_regs.insert(val, regs);
                if ra_idx != 0 {
                    regs.push_into(&mut ra_params);
                }
            }
            if ra_idx != 0 {
                lowerer.vcode.blocks[ra_idx].params = ra_params;
            }
        }

        Ok(lowerer)
    }

    #[inline]
    fn resolve(&self, v: ir::Value) -> ir::Value {
        self.func.dfg.resolve_aliases(v)
    }

    #[inline]
    fn val_type(&self, v: ir::Value) -> Type {
        self.func.dfg.value_type(self.resolve(v))
    }

    #[inline]
    fn regs_of(&mut self, v: ir::Value) -> ValRegs {
        let v = self.resolve(v);
        if let Some(&vr) = self.val_regs.get(&v) {
            return vr;
        }
        let ty = self.func.dfg.value_type(v);
        let regs = if is_64bit_type(ty) {
            let (lo, hi) = self.vcode.alloc_vreg_pair();
            ValRegs::Pair(lo, hi)
        } else {
            ValRegs::Single(self.vcode.alloc_vreg())
        };
        self.val_regs.insert(v, regs);
        regs
    }

    #[inline]
    fn single_use(&self, v: ir::Value) -> bool {
        let v = self.resolve(v);
        self.use_counts.get(&v).copied().unwrap_or(0) == 1
    }

    fn const_int_def(&self, v: ir::Value) -> Option<(ir::Inst, i64)> {
        let v = self.resolve(v);
        if let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(v)
            && let InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } = self.func.dfg.insts[def_inst]
        {
            return Some((def_inst, imm.bits()));
        }
        None
    }

    fn emit_imm32(&mut self, blk: RaBlock, val: u32) -> VReg {
        let dst = self.vcode.alloc_vreg();
        self.vcode
            .push_inst(blk, MipsInst::Imm32 { val }, &[Operand::reg_def(dst)]);
        dst
    }

    fn emit_alu32_bin(&mut self, blk: RaBlock, op: Alu32BinOp, lhs: VReg, rhs: VReg) -> VReg {
        let dst = self.vcode.alloc_vreg();
        self.vcode.push_inst(
            blk,
            MipsInst::Alu32Bin { op },
            &[
                Operand::reg_def(dst),
                Operand::reg_use(lhs),
                Operand::reg_use(rhs),
            ],
        );
        dst
    }

    fn emit_alu32_imm(&mut self, blk: RaBlock, op: Alu32ImmOp, lhs: VReg, imm: i32) -> VReg {
        let dst = self.vcode.alloc_vreg();
        self.vcode.push_inst(
            blk,
            MipsInst::Alu32Imm { op, imm },
            &[Operand::reg_def(dst), Operand::reg_use(lhs)],
        );
        dst
    }

    fn emit_alu32_un(&mut self, blk: RaBlock, op: Alu32UnOp, src: VReg) -> VReg {
        let dst = self.vcode.alloc_vreg();
        self.vcode.push_inst(
            blk,
            MipsInst::Alu32Un { op },
            &[Operand::reg_def(dst), Operand::reg_use(src)],
        );
        dst
    }

    /// Normalizes a sub-word `I8`/`I16` value into a clean 32-bit GPR (`signed` or unsigned).
    fn normalize_narrow(&mut self, blk: RaBlock, ty: Type, v: VReg, signed: bool) -> VReg {
        match (ty.bits(), signed) {
            (8, false) => self.emit_alu32_imm(blk, Alu32ImmOp::And, v, 0xFF),
            (8, true) => self.emit_alu32_un(blk, Alu32UnOp::Sext8, v),
            (16, false) => self.emit_alu32_imm(blk, Alu32ImmOp::And, v, 0xFFFF),
            (16, true) => self.emit_alu32_un(blk, Alu32UnOp::Sext16, v),
            _ => v,
        }
    }

    /// Normalizes outgoing O32 call arguments according to the callee signature's
    /// `ArgumentExtension` (`Sext`/`Uext`) for sub-32-bit (`I8`/`I16`) parameters.
    fn prepare_o32_call_args(
        &mut self,
        blk: RaBlock,
        sig_ref: ir::SigRef,
        arg_vals: &[ir::Value],
    ) -> Result<Vec<ValRegs>> {
        let sig = &self.func.dfg.signatures[sig_ref];
        if sig.returns.len() > 1 {
            return Err(InternalError(format!(
                "mips backend: multi-value call signature return ({}) unsupported",
                sig.returns.len()
            )));
        }
        for p in &sig.params {
            validate_mips_type(p.value_type)?;
        }
        for r in &sig.returns {
            validate_mips_type(r.value_type)?;
        }
        let param_exts: Vec<ArgumentExtension> = sig.params.iter().map(|p| p.extension).collect();
        let mut arg_regs = Vec::with_capacity(arg_vals.len());
        for (i, &val) in arg_vals.iter().enumerate() {
            let ty = self.val_type(val);
            let mut regs = self.regs_of(val);
            if ty.bits() < 32
                && let Some(&ext) = param_exts.get(i)
            {
                match ext {
                    ArgumentExtension::Sext => {
                        let v = regs.single()?;
                        regs = ValRegs::Single(self.normalize_narrow(blk, ty, v, true));
                    }
                    ArgumentExtension::Uext => {
                        let v = regs.single()?;
                        regs = ValRegs::Single(self.normalize_narrow(blk, ty, v, false));
                    }
                    ArgumentExtension::None => {}
                }
            }
            arg_regs.push(regs);
        }
        Ok(arg_regs)
    }

    /// Emits an O32-ABI call (`$a0..$a3` + 8-byte aligned 64-bit args + stack args + `$v0`/`$v1`).
    fn emit_o32_call(
        &mut self,
        blk: RaBlock,
        target: CallTargetKind,
        indirect_fn: Option<VReg>,
        args: &[ValRegs],
        ret: Option<ValRegs>,
    ) {
        self.vcode.has_calls = true;
        let mut ops: Vec<Operand> = Vec::with_capacity(args.len() * 2 + 4);
        let mut word_slot: usize = 0;

        for &arg in args {
            match arg {
                ValRegs::Single(v) => {
                    if word_slot < 4 {
                        ops.push(Operand::reg_fixed_use(v, INT_ARG_REGS[word_slot].preg()));
                    } else {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::StoreOutgoingStackArg {
                                byte_off: (word_slot * 4) as i32,
                            },
                            &[Operand::reg_use(v)],
                        );
                    }
                    word_slot += 1;
                }
                ValRegs::Pair(lo, hi) => {
                    // O32 rule: 64-bit arguments align to an even 4-byte word slot.
                    word_slot = (word_slot + 1) & !1;
                    if word_slot < 4 {
                        ops.push(Operand::reg_fixed_use(lo, INT_ARG_REGS[word_slot].preg()));
                        ops.push(Operand::reg_fixed_use(
                            hi,
                            INT_ARG_REGS[word_slot + 1].preg(),
                        ));
                    } else {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::StoreOutgoingStackArg {
                                byte_off: (word_slot * 4) as i32,
                            },
                            &[Operand::reg_use(lo)],
                        );
                        self.vcode.push_inst(
                            blk,
                            MipsInst::StoreOutgoingStackArg {
                                byte_off: ((word_slot + 1) * 4) as i32,
                            },
                            &[Operand::reg_use(hi)],
                        );
                    }
                    word_slot += 2;
                }
            }
        }

        let needed_bytes = ((word_slot * 4).max(16) + 7) & !7;
        if needed_bytes > self.vcode.max_outgoing_stack_bytes {
            self.vcode.max_outgoing_stack_bytes = needed_bytes;
        }

        if let Some(fn_vreg) = indirect_fn {
            ops.push(Operand::reg_use(fn_vreg));
        }

        let mut ret_pregs: Vec<PReg> = Vec::with_capacity(2);
        if let Some(r) = ret {
            match r {
                ValRegs::Single(v) => {
                    ops.push(Operand::reg_fixed_def(v, Gpr::V0.preg()));
                    ret_pregs.push(Gpr::V0.preg());
                }
                ValRegs::Pair(lo, hi) => {
                    ops.push(Operand::reg_fixed_def(lo, Gpr::V0.preg()));
                    ops.push(Operand::reg_fixed_def(hi, Gpr::V1.preg()));
                    ret_pregs.push(Gpr::V0.preg());
                    ret_pregs.push(Gpr::V1.preg());
                }
            }
        }

        let clobbers = MipsVCode::build_call_clobbers(&ret_pregs);
        self.vcode
            .push_inst(blk, MipsInst::Call { target, clobbers }, &ops);
    }

    fn emit_builtin_call(
        &mut self,
        blk: RaBlock,
        builtin: MipsBuiltin,
        args: &[ValRegs],
        ret: Option<ValRegs>,
    ) {
        self.emit_o32_call(blk, CallTargetKind::Builtin(builtin), None, args, ret);
    }

    /// Lower entry block parameters following MIPS32 O32 ABI (`$a0..$a3` + 8-byte aligned 64-bit
    /// args + incoming stack slots at `[caller_sp + slot*4]`).
    ///
    /// All incoming register arguments (`$a0..$a3`) MUST be defined simultaneously by a single
    /// [`MipsInst::ArgDef`] at instruction 0 so `regalloc2` models them as concurrently live from
    /// function entry and never emits an `Edit::Move` that clobbers an unread `$a1..$a3` register.
    ///
    /// When `fresh_regs` is `true` (pre-entry block mode), allocates fresh incoming `VReg`s and
    /// returns them in block-parameter order to pass as `branch_args` into the CLIF entry block.
    fn lower_entry_params(
        &mut self,
        entry_clif: ir::Block,
        entry_ra: RaBlock,
        fresh_regs: bool,
    ) -> Vec<VReg> {
        let params: Vec<ir::Value> = self.func.dfg.block_params(entry_clif).to_vec();
        let mut word_slot: usize = 0;
        let mut reg_arg_ops: Vec<Operand> = Vec::with_capacity(4);
        let mut stack_loads: Vec<(i32, VReg)> = Vec::new();
        let mut branch_args: Vec<VReg> = Vec::with_capacity(params.len() * 2);

        for val in params {
            let regs = if fresh_regs {
                let ty = self.val_type(val);
                if is_64bit_type(ty) {
                    let (lo, hi) = self.vcode.alloc_vreg_pair();
                    ValRegs::Pair(lo, hi)
                } else {
                    ValRegs::Single(self.vcode.alloc_vreg())
                }
            } else {
                self.regs_of(val)
            };
            if fresh_regs {
                regs.push_into(&mut branch_args);
            }
            match regs {
                ValRegs::Single(v) => {
                    if word_slot < 4 {
                        reg_arg_ops.push(Operand::reg_fixed_def(v, INT_ARG_REGS[word_slot].preg()));
                    } else {
                        stack_loads.push(((word_slot * 4) as i32, v));
                    }
                    word_slot += 1;
                }
                ValRegs::Pair(lo, hi) => {
                    word_slot = (word_slot + 1) & !1;
                    if word_slot < 4 {
                        reg_arg_ops
                            .push(Operand::reg_fixed_def(lo, INT_ARG_REGS[word_slot].preg()));
                        reg_arg_ops.push(Operand::reg_fixed_def(
                            hi,
                            INT_ARG_REGS[word_slot + 1].preg(),
                        ));
                    } else {
                        stack_loads.push(((word_slot * 4) as i32, lo));
                        stack_loads.push((((word_slot + 1) * 4) as i32, hi));
                    }
                    word_slot += 2;
                }
            }
        }

        if !reg_arg_ops.is_empty() {
            self.vcode
                .push_inst(entry_ra, MipsInst::ArgDef, &reg_arg_ops);
        }
        for (byte_off, v) in stack_loads {
            self.vcode.push_inst(
                entry_ra,
                MipsInst::LoadIncomingStackArg { byte_off },
                &[Operand::reg_def(v)],
            );
        }
        branch_args
    }

    /// Resolves a branch edge, inserting a critical-edge trampoline block when required by `regalloc2`.
    fn resolve_edge(
        &mut self,
        src_is_multi_succ: bool,
        bc: BlockCall,
        force_split: bool,
    ) -> (RaBlock, Vec<VReg>) {
        let target_clif = bc.block(&self.func.dfg.value_lists);
        let target_ra = self.blk_map[&target_clif];
        let clif_args = block_call_values(self.func, bc);
        let mut vreg_args = Vec::with_capacity(clif_args.len() * 2);
        for v in clif_args {
            let regs = self.regs_of(v);
            regs.push_into(&mut vreg_args);
        }

        let target_preds = self
            .clif_pred_counts
            .get(&target_clif)
            .copied()
            .unwrap_or(1);
        let needs_split = force_split || (src_is_multi_succ && target_preds > 1);
        if needs_split {
            let tramp_idx = self.vcode.blocks.len();
            let tramp_blk = RaBlock::new(tramp_idx);
            let is_cold = self.func.layout.is_cold(target_clif);
            self.vcode.blocks.push(BlockInfo {
                inst_start: 0,
                inst_end: 0,
                params: Vec::new(),
                succs: Vec::new(),
                preds: Vec::new(),
                is_cold,
            });
            self.vcode.branch_args.push(Vec::new());
            self.trampolines
                .push((tramp_blk, target_ra, vreg_args, is_cold));
            (tramp_blk, Vec::new())
        } else {
            (target_ra, vreg_args)
        }
    }

    fn lower_all(mut self, reachable: &[ir::Block]) -> Result<MipsVCode> {
        if reachable.is_empty() {
            return Err(InternalError(
                "mips backend: function has no entry block".into(),
            ));
        }

        if self.has_pre_entry {
            let pre_entry = RaBlock::new(0);
            let clif_entry = reachable[0];
            let entry_ra = self.blk_map[&clif_entry];
            self.vcode.blocks[0].inst_start = self.vcode.insts.len() as u32;
            let incoming_args = self.lower_entry_params(clif_entry, pre_entry, true);
            self.vcode
                .push_inst(pre_entry, MipsInst::Jump { target: entry_ra }, &[]);
            self.vcode.blocks[0].succs.push(entry_ra);
            self.vcode.branch_args[0].push(incoming_args);
            self.vcode.blocks[0].inst_end = self.vcode.insts.len() as u32;
        }

        for (idx, &clif_blk) in reachable.iter().enumerate() {
            let ra_blk = self.blk_map[&clif_blk];
            self.vcode.blocks[ra_blk.index()].inst_start = self.vcode.insts.len() as u32;
            if idx == 0 && !self.has_pre_entry {
                let _ = self.lower_entry_params(clif_blk, ra_blk, false);
            }

            // Detect single-use 32-bit `icmp` + `brif` fusion inside the same block.
            let insts: Vec<ir::Inst> = self.func.layout.block_insts(clif_blk).collect();
            let fused_brif = self.detect_brif_fusion(clif_blk, &insts);
            if let Some((cmp_inst, _, _, _)) = fused_brif {
                self.fused_insts.insert(cmp_inst);
            }

            for inst in insts {
                if self.fused_insts.contains(&inst) {
                    continue;
                }
                self.lower_inst(clif_blk, ra_blk, inst, fused_brif)?;
            }

            self.vcode.blocks[ra_blk.index()].inst_end = self.vcode.insts.len() as u32;
        }

        // Emit deferred critical-edge trampoline blocks.
        let trampolines = std::mem::take(&mut self.trampolines);
        for (tramp_blk, target_ra, args, _is_cold) in trampolines {
            self.vcode.blocks[tramp_blk.index()].inst_start = self.vcode.insts.len() as u32;
            self.vcode
                .push_inst(tramp_blk, MipsInst::Jump { target: target_ra }, &[]);
            self.vcode.blocks[tramp_blk.index()].succs.push(target_ra);
            self.vcode.branch_args[tramp_blk.index()].push(args);
            self.vcode.blocks[tramp_blk.index()].inst_end = self.vcode.insts.len() as u32;
        }

        // Populate exact predecessor lists matching successor lists (required by `regalloc2`),
        // then canonicalize all blocks (including critical-edge trampolines) into strict RPO.
        self.vcode.canonicalize_rpo();

        Ok(self.vcode)
    }

    /// Detects a single-use 32-bit `icmp` feeding the block's terminating `brif`.
    fn detect_brif_fusion(
        &self,
        clif_blk: ir::Block,
        insts: &[ir::Inst],
    ) -> Option<(ir::Inst, IntCmpKind, ir::Value, ir::Value)> {
        let &last = insts.last()?;
        let InstructionData::Brif { arg, .. } = self.func.dfg.insts[last] else {
            return None;
        };
        let cond = self.resolve(arg);
        if !self.single_use(cond) {
            return None;
        }
        let ValueDef::Result(def_inst, 0) = self.func.dfg.value_def(cond) else {
            return None;
        };
        if self.func.layout.inst_block(def_inst) != Some(clif_blk) {
            return None;
        }
        if let InstructionData::IntCompare {
            cond: cc,
            args: [lhs, rhs],
            ..
        } = self.func.dfg.insts[def_inst]
            && self.val_type(lhs) == types::I32
        {
            return Some((def_inst, map_int_cc(cc), lhs, rhs));
        }
        None
    }

    fn lower_inst(
        &mut self,
        _clif_blk: ir::Block,
        blk: RaBlock,
        inst: ir::Inst,
        fused_brif: Option<(ir::Inst, IntCmpKind, ir::Value, ir::Value)>,
    ) -> Result<()> {
        let data = self.func.dfg.insts[inst];
        let results = self.func.dfg.inst_results(inst);
        let res0 = results.first().copied();

        match data {
            InstructionData::NullAry { opcode } => match opcode {
                Opcode::Nop => {}
                Opcode::Fence => {
                    self.vcode.push_inst(blk, MipsInst::Fence, &[]);
                }
                Opcode::Debugtrap => {
                    self.vcode.push_inst(blk, MipsInst::DebugTrap, &[]);
                }
                _ => {
                    return Err(InternalError(format!(
                        "mips backend: unsupported NullAry opcode {opcode}"
                    )));
                }
            },

            InstructionData::Trap { .. } => {
                self.vcode.push_inst(blk, MipsInst::Trap, &[]);
            }

            InstructionData::CondTrap { opcode, arg, .. } => {
                let trap_if_zero = match opcode {
                    Opcode::Trapz => true,
                    Opcode::Trapnz => false,
                    _ => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported CondTrap opcode {opcode}"
                        )));
                    }
                };
                let cond_ty = self.val_type(arg);
                let cond_v = if is_64bit_type(cond_ty) {
                    let (lo, hi) = self.regs_of(arg).pair()?;
                    self.emit_alu32_bin(blk, Alu32BinOp::Or, lo, hi)
                } else {
                    let c0 = self.regs_of(arg).single()?;
                    self.normalize_narrow(blk, cond_ty, c0, false)
                };
                self.vcode.push_inst(
                    blk,
                    MipsInst::CondTrap { trap_if_zero },
                    &[Operand::reg_use(cond_v)],
                );
            }

            InstructionData::UnaryImm { opcode, imm } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("UnaryImm missing result".into()))?;
                let ty = self.val_type(dst_val);
                let bits = imm.bits() as u64;
                match opcode {
                    Opcode::Iconst => match self.regs_of(dst_val) {
                        ValRegs::Single(dst) => {
                            let val = bits as u32;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Imm32 { val },
                                &[Operand::reg_def(dst)],
                            );
                        }
                        ValRegs::Pair(lo, hi) => {
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Imm32 { val: bits as u32 },
                                &[Operand::reg_def(lo)],
                            );
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Imm32 {
                                    val: (bits >> 32) as u32,
                                },
                                &[Operand::reg_def(hi)],
                            );
                        }
                    },
                    _ => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported UnaryImm opcode {opcode} ({ty})"
                        )));
                    }
                }
            }

            InstructionData::UnaryIeee32 { imm, .. } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("UnaryIeee32 missing result".into()))?;
                let dst = self.regs_of(dst_val).single()?;
                self.vcode.push_inst(
                    blk,
                    MipsInst::Imm32 { val: imm.bits() },
                    &[Operand::reg_def(dst)],
                );
            }

            InstructionData::UnaryIeee64 { imm, .. } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("UnaryIeee64 missing result".into()))?;
                let (lo, hi) = self.regs_of(dst_val).pair()?;
                let bits = imm.bits();
                self.vcode.push_inst(
                    blk,
                    MipsInst::Imm32 { val: bits as u32 },
                    &[Operand::reg_def(lo)],
                );
                self.vcode.push_inst(
                    blk,
                    MipsInst::Imm32 {
                        val: (bits >> 32) as u32,
                    },
                    &[Operand::reg_def(hi)],
                );
            }

            InstructionData::StackAddr {
                stack_slot, offset, ..
            } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("StackAddr missing result".into()))?;
                let dst = self.regs_of(dst_val).single()?;
                let slot = self.slot_map[&stack_slot];
                self.vcode.push_inst(
                    blk,
                    MipsInst::StackAddr {
                        slot,
                        offset: i32::from(offset),
                    },
                    &[Operand::reg_def(dst)],
                );
            }

            InstructionData::Load {
                opcode,
                arg,
                offset,
                flags,
            } => {
                let dst_val = res0.ok_or_else(|| InternalError("Load missing result".into()))?;
                let ty = self.val_type(dst_val);
                let aligned = self.func.dfg.mem_flags[flags].aligned();
                if opcode == Opcode::Load
                    && aligned
                    && let ValueDef::Result(def_inst, 0) =
                        self.func.dfg.value_def(self.resolve(arg))
                    && let InstructionData::StackAddr {
                        stack_slot,
                        offset: slot_off,
                        ..
                    } = self.func.dfg.insts[def_inst]
                {
                    let slot = self.slot_map[&stack_slot];
                    if let Some(off) = i32::from(slot_off).checked_add(i32::from(offset))
                        && off.trailing_zeros() >= 2
                    {
                        if is_64bit_type(ty) {
                            let (lo, hi) = self.regs_of(dst_val).pair()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::StackLoad64 { slot, offset: off },
                                &[Operand::reg_def(lo), Operand::reg_def(hi)],
                            );
                            return Ok(());
                        } else if matches!(ty, types::I32 | types::F32) {
                            let dst = self.regs_of(dst_val).single()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::StackLoad32 { slot, offset: off },
                                &[Operand::reg_def(dst)],
                            );
                            return Ok(());
                        }
                    }
                }
                let base = self.regs_of(arg).single()?;
                let off = i32::from(offset);
                match opcode {
                    Opcode::Load => {
                        if is_64bit_type(ty) {
                            let (lo, hi) = self.regs_of(dst_val).pair()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Load64 {
                                    offset: off,
                                    aligned,
                                },
                                &[
                                    Operand::reg_def(lo),
                                    Operand::reg_def(hi),
                                    Operand::reg_use(base),
                                ],
                            );
                        } else {
                            let kind = match ty {
                                types::I8 => LoadKind32::U8,
                                types::I16 => LoadKind32::U16,
                                types::I32 | types::F32 => LoadKind32::I32,
                                _ => {
                                    return Err(InternalError(format!(
                                        "mips backend: unsupported Load type {ty}"
                                    )));
                                }
                            };
                            let dst = self.regs_of(dst_val).single()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Load32 {
                                    kind,
                                    offset: off,
                                    aligned,
                                },
                                &[Operand::reg_def(dst), Operand::reg_use(base)],
                            );
                        }
                    }
                    Opcode::Uload8
                    | Opcode::Sload8
                    | Opcode::Uload16
                    | Opcode::Sload16
                    | Opcode::Uload32
                    | Opcode::Sload32 => {
                        let kind = match opcode {
                            Opcode::Uload8 => LoadKind32::U8,
                            Opcode::Sload8 => LoadKind32::S8,
                            Opcode::Uload16 => LoadKind32::U16,
                            Opcode::Sload16 => LoadKind32::S16,
                            _ => LoadKind32::I32,
                        };
                        let signed =
                            matches!(opcode, Opcode::Sload8 | Opcode::Sload16 | Opcode::Sload32);
                        if is_64bit_type(ty) {
                            let (lo, hi) = self.regs_of(dst_val).pair()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Load32 {
                                    kind,
                                    offset: off,
                                    aligned,
                                },
                                &[Operand::reg_def(lo), Operand::reg_use(base)],
                            );
                            if signed {
                                self.vcode.push_inst(
                                    blk,
                                    MipsInst::Alu32Imm {
                                        op: Alu32ImmOp::Sshr,
                                        imm: 31,
                                    },
                                    &[Operand::reg_def(hi), Operand::reg_use(lo)],
                                );
                            } else {
                                self.vcode.push_inst(
                                    blk,
                                    MipsInst::Imm32 { val: 0 },
                                    &[Operand::reg_def(hi)],
                                );
                            }
                        } else {
                            let dst = self.regs_of(dst_val).single()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Load32 {
                                    kind,
                                    offset: off,
                                    aligned,
                                },
                                &[Operand::reg_def(dst), Operand::reg_use(base)],
                            );
                        }
                    }
                    _ => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported Load opcode {opcode}"
                        )));
                    }
                }
            }

            InstructionData::Store {
                opcode,
                args: [val, addr],
                offset,
                flags,
            } => {
                let ty = self.val_type(val);
                let aligned = self.func.dfg.mem_flags[flags].aligned();
                if opcode == Opcode::Store
                    && aligned
                    && let ValueDef::Result(def_inst, 0) =
                        self.func.dfg.value_def(self.resolve(addr))
                    && let InstructionData::StackAddr {
                        stack_slot,
                        offset: slot_off,
                        ..
                    } = self.func.dfg.insts[def_inst]
                {
                    let slot = self.slot_map[&stack_slot];
                    if let Some(off) = i32::from(slot_off).checked_add(i32::from(offset))
                        && off.trailing_zeros() >= 2
                    {
                        if is_64bit_type(ty) {
                            let (lo, hi) = self.regs_of(val).pair()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::StackStore64 { slot, offset: off },
                                &[Operand::reg_use(lo), Operand::reg_use(hi)],
                            );
                            return Ok(());
                        } else if matches!(ty, types::I32 | types::F32) {
                            let src = self.regs_of(val).single()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::StackStore32 { slot, offset: off },
                                &[Operand::reg_use(src)],
                            );
                            return Ok(());
                        }
                    }
                }
                let base = self.regs_of(addr).single()?;
                let off = i32::from(offset);
                match opcode {
                    Opcode::Store => {
                        if is_64bit_type(ty) {
                            let (lo, hi) = self.regs_of(val).pair()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Store64 {
                                    offset: off,
                                    aligned,
                                },
                                &[
                                    Operand::reg_use(lo),
                                    Operand::reg_use(hi),
                                    Operand::reg_use(base),
                                ],
                            );
                        } else {
                            let kind = match ty {
                                types::I8 => StoreKind32::I8,
                                types::I16 => StoreKind32::I16,
                                types::I32 | types::F32 => StoreKind32::I32,
                                _ => {
                                    return Err(InternalError(format!(
                                        "mips backend: unsupported Store type {ty}"
                                    )));
                                }
                            };
                            let src = self.regs_of(val).single()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Store32 {
                                    kind,
                                    offset: off,
                                    aligned,
                                },
                                &[Operand::reg_use(src), Operand::reg_use(base)],
                            );
                        }
                    }
                    Opcode::Istore8 | Opcode::Istore16 | Opcode::Istore32 => {
                        let kind = match opcode {
                            Opcode::Istore8 => StoreKind32::I8,
                            Opcode::Istore16 => StoreKind32::I16,
                            _ => StoreKind32::I32,
                        };
                        let src = self.regs_of(val).low_word();
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Store32 {
                                kind,
                                offset: off,
                                aligned,
                            },
                            &[Operand::reg_use(src), Operand::reg_use(base)],
                        );
                    }
                    _ => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported Store opcode {opcode}"
                        )));
                    }
                }
            }

            InstructionData::LoadNoOffset { opcode, arg, flags } => match opcode {
                Opcode::Bitcast => {
                    let dst_val =
                        res0.ok_or_else(|| InternalError("Bitcast missing result".into()))?;
                    let dst_r = self.regs_of(dst_val);
                    let src_r = self.regs_of(arg);
                    match (dst_r, src_r) {
                        (ValRegs::Single(d), ValRegs::Single(s)) => {
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Mov,
                                &[Operand::reg_def(d), Operand::reg_use(s)],
                            );
                        }
                        (ValRegs::Pair(dl, dh), ValRegs::Pair(sl, sh)) => {
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Mov,
                                &[Operand::reg_def(dl), Operand::reg_use(sl)],
                            );
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Mov,
                                &[Operand::reg_def(dh), Operand::reg_use(sh)],
                            );
                        }
                        _ => {
                            return Err(InternalError(format!(
                                "mips backend: mismatched bitcast widths ({:?} -> {:?})",
                                self.val_type(arg),
                                self.val_type(dst_val)
                            )));
                        }
                    }
                }
                Opcode::AtomicLoad => {
                    let dst_val =
                        res0.ok_or_else(|| InternalError("AtomicLoad missing result".into()))?;
                    let ty = self.val_type(dst_val);
                    let addr = self.regs_of(arg).single()?;
                    if ty == types::I64 {
                        let dst = self.regs_of(dst_val);
                        self.emit_builtin_call(
                            blk,
                            MipsBuiltin::AtomicLoad64,
                            &[ValRegs::Single(addr)],
                            Some(dst),
                        );
                    } else {
                        let bytes = match ty {
                            types::I8 => 1,
                            types::I16 => 2,
                            types::I32 => 4,
                            _ => {
                                return Err(InternalError(format!(
                                    "mips backend: unsupported AtomicLoad type {ty}"
                                )));
                            }
                        };
                        let dst = self.regs_of(dst_val).single()?;
                        // VM-internal IC Acquire loads set `MemFlags::volatile(true)` (matching
                        // PPC64 backend) to omit the leading heavyweight `sync` while keeping the
                        // trailing Acquire `sync`. Java `volatile` loads retain full SeqCst fences.
                        let acquire_only = self.func.dfg.mem_flags[flags].volatile();
                        self.vcode.push_inst(
                            blk,
                            MipsInst::AtomicLoad32 {
                                bytes,
                                acquire_only,
                            },
                            &[Operand::reg_def(dst), Operand::reg_use(addr)],
                        );
                    }
                }
                _ => {
                    return Err(InternalError(format!(
                        "mips backend: unsupported LoadNoOffset opcode {opcode}"
                    )));
                }
            },

            InstructionData::StoreNoOffset {
                opcode,
                args: [val, addr],
                ..
            } => match opcode {
                Opcode::AtomicStore => {
                    let ty = self.val_type(val);
                    let addr_v = self.regs_of(addr).single()?;
                    if ty == types::I64 {
                        let val_r = self.regs_of(val);
                        self.emit_builtin_call(
                            blk,
                            MipsBuiltin::AtomicStore64,
                            &[ValRegs::Single(addr_v), val_r],
                            None,
                        );
                    } else {
                        let bytes = match ty {
                            types::I8 => 1,
                            types::I16 => 2,
                            types::I32 => 4,
                            _ => {
                                return Err(InternalError(format!(
                                    "mips backend: unsupported AtomicStore type {ty}"
                                )));
                            }
                        };
                        let src = self.regs_of(val).single()?;
                        self.vcode.push_inst(
                            blk,
                            MipsInst::AtomicStore32 { bytes },
                            &[Operand::reg_use(src), Operand::reg_use(addr_v)],
                        );
                    }
                }
                _ => {
                    return Err(InternalError(format!(
                        "mips backend: unsupported StoreNoOffset opcode {opcode}"
                    )));
                }
            },

            InstructionData::Ternary {
                opcode,
                args: [a, b, c],
            } => {
                let dst_val = res0.ok_or_else(|| InternalError("Ternary missing result".into()))?;
                let ty = self.val_type(dst_val);
                match opcode {
                    Opcode::Select | Opcode::SelectSpectreGuard => {
                        let cond_ty = self.val_type(a);
                        let cond = if is_64bit_type(cond_ty) {
                            let (lo, hi) = self.regs_of(a).pair()?;
                            self.emit_alu32_bin(blk, Alu32BinOp::Or, lo, hi)
                        } else {
                            let c0 = self.regs_of(a).single()?;
                            self.normalize_narrow(blk, cond_ty, c0, false)
                        };
                        if is_64bit_type(ty) {
                            let (d_lo, d_hi) = self.regs_of(dst_val).pair()?;
                            let (t_lo, t_hi) = self.regs_of(b).pair()?;
                            let (f_lo, f_hi) = self.regs_of(c).pair()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Select32,
                                &[
                                    Operand::reg_def(d_lo),
                                    Operand::reg_use(cond),
                                    Operand::reg_use(t_lo),
                                    Operand::reg_use(f_lo),
                                ],
                            );
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Select32,
                                &[
                                    Operand::reg_def(d_hi),
                                    Operand::reg_use(cond),
                                    Operand::reg_use(t_hi),
                                    Operand::reg_use(f_hi),
                                ],
                            );
                        } else {
                            let dst = self.regs_of(dst_val).single()?;
                            let tv = self.regs_of(b).single()?;
                            let fv = self.regs_of(c).single()?;
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Select32,
                                &[
                                    Operand::reg_def(dst),
                                    Operand::reg_use(cond),
                                    Operand::reg_use(tv),
                                    Operand::reg_use(fv),
                                ],
                            );
                        }
                    }
                    Opcode::Bitselect => {
                        // `(a & b) | (!a & c)`
                        if is_64bit_type(ty) {
                            let (d_lo, d_hi) = self.regs_of(dst_val).pair()?;
                            let (a_lo, a_hi) = self.regs_of(a).pair()?;
                            let (b_lo, b_hi) = self.regs_of(b).pair()?;
                            let (c_lo, c_hi) = self.regs_of(c).pair()?;
                            let sel_true_lo = self.emit_alu32_bin(blk, Alu32BinOp::And, a_lo, b_lo);
                            let inv_mask_lo = self.emit_alu32_un(blk, Alu32UnOp::Bnot, a_lo);
                            let sel_false_lo =
                                self.emit_alu32_bin(blk, Alu32BinOp::And, inv_mask_lo, c_lo);
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Alu32Bin { op: Alu32BinOp::Or },
                                &[
                                    Operand::reg_def(d_lo),
                                    Operand::reg_use(sel_true_lo),
                                    Operand::reg_use(sel_false_lo),
                                ],
                            );
                            let sel_true_hi = self.emit_alu32_bin(blk, Alu32BinOp::And, a_hi, b_hi);
                            let inv_mask_hi = self.emit_alu32_un(blk, Alu32UnOp::Bnot, a_hi);
                            let sel_false_hi =
                                self.emit_alu32_bin(blk, Alu32BinOp::And, inv_mask_hi, c_hi);
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Alu32Bin { op: Alu32BinOp::Or },
                                &[
                                    Operand::reg_def(d_hi),
                                    Operand::reg_use(sel_true_hi),
                                    Operand::reg_use(sel_false_hi),
                                ],
                            );
                        } else {
                            let dst = self.regs_of(dst_val).single()?;
                            let av = self.regs_of(a).single()?;
                            let bv = self.regs_of(b).single()?;
                            let cv = self.regs_of(c).single()?;
                            let ab = self.emit_alu32_bin(blk, Alu32BinOp::And, av, bv);
                            let na = self.emit_alu32_un(blk, Alu32UnOp::Bnot, av);
                            let nc = self.emit_alu32_bin(blk, Alu32BinOp::And, na, cv);
                            self.vcode.push_inst(
                                blk,
                                MipsInst::Alu32Bin { op: Alu32BinOp::Or },
                                &[
                                    Operand::reg_def(dst),
                                    Operand::reg_use(ab),
                                    Operand::reg_use(nc),
                                ],
                            );
                        }
                    }
                    Opcode::Fma => {
                        let builtin = if ty == types::F64 {
                            MipsBuiltin::F64Fma
                        } else {
                            MipsBuiltin::F32Fma
                        };
                        let ra = self.regs_of(a);
                        let rb = self.regs_of(b);
                        let rc = self.regs_of(c);
                        let dst = self.regs_of(dst_val);
                        self.emit_builtin_call(blk, builtin, &[ra, rb, rc], Some(dst));
                    }
                    _ => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported Ternary opcode {opcode}"
                        )));
                    }
                }
            }

            InstructionData::AtomicCas {
                args: [addr, expected, desired],
                ..
            } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("AtomicCas missing result".into()))?;
                let ty = self.val_type(dst_val);
                let addr_v = self.regs_of(addr).single()?;
                if ty == types::I64 {
                    let exp_r = self.regs_of(expected);
                    let des_r = self.regs_of(desired);
                    let dst_r = self.regs_of(dst_val);
                    self.emit_builtin_call(
                        blk,
                        MipsBuiltin::AtomicCas64,
                        &[ValRegs::Single(addr_v), exp_r, des_r],
                        Some(dst_r),
                    );
                } else {
                    let bytes = match ty {
                        types::I8 => 1,
                        types::I16 => 2,
                        types::I32 => 4,
                        _ => {
                            return Err(InternalError(format!(
                                "mips backend: unsupported AtomicCas type {ty}"
                            )));
                        }
                    };
                    let dst = self.regs_of(dst_val).single()?;
                    let exp = self.regs_of(expected).single()?;
                    let des = self.regs_of(desired).single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::AtomicCas32 { bytes },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(addr_v),
                            Operand::reg_use(exp),
                            Operand::reg_use(des),
                        ],
                    );
                }
            }

            InstructionData::AtomicRmw {
                op,
                args: [addr, val],
                ..
            } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("AtomicRmw missing result".into()))?;
                let ty = self.val_type(dst_val);
                let addr_v = self.regs_of(addr).single()?;
                let (kind, code) = match op {
                    AtomicRmwOp::Xchg => (AtomicRmwKind::Xchg, MipsAtomicRmwCode::Xchg),
                    AtomicRmwOp::Add => (AtomicRmwKind::Add, MipsAtomicRmwCode::Add),
                    AtomicRmwOp::Sub => (AtomicRmwKind::Sub, MipsAtomicRmwCode::Sub),
                    AtomicRmwOp::And => (AtomicRmwKind::And, MipsAtomicRmwCode::And),
                    AtomicRmwOp::Or => (AtomicRmwKind::Or, MipsAtomicRmwCode::Or),
                    AtomicRmwOp::Xor => (AtomicRmwKind::Xor, MipsAtomicRmwCode::Xor),
                    _ => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported AtomicRmw op {op:?}"
                        )));
                    }
                };
                if ty == types::I64 {
                    let op_v = self.emit_imm32(blk, code as u32);
                    let val_r = self.regs_of(val);
                    let dst_r = self.regs_of(dst_val);
                    self.emit_builtin_call(
                        blk,
                        MipsBuiltin::AtomicRmw64,
                        &[ValRegs::Single(addr_v), ValRegs::Single(op_v), val_r],
                        Some(dst_r),
                    );
                } else {
                    let bytes = match ty {
                        types::I8 => 1,
                        types::I16 => 2,
                        types::I32 => 4,
                        _ => {
                            return Err(InternalError(format!(
                                "mips backend: unsupported AtomicRmw type {ty}"
                            )));
                        }
                    };
                    let dst = self.regs_of(dst_val).single()?;
                    let src = self.regs_of(val).single()?;
                    if bytes < 4 {
                        // Sub-word `ll`/`sc` requires register-only temporaries so zero memory
                        // accesses occur between `ll` and `sc`.
                        let tmp_old = self.vcode.alloc_vreg();
                        let tmp_new = self.vcode.alloc_vreg();
                        self.vcode.push_inst(
                            blk,
                            MipsInst::AtomicRmw32 { op: kind, bytes },
                            &[
                                Operand::reg_def(dst),
                                Operand::reg_use(addr_v),
                                Operand::reg_use(src),
                                Operand::reg_temp(tmp_old),
                                Operand::reg_temp(tmp_new),
                            ],
                        );
                    } else {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::AtomicRmw32 { op: kind, bytes },
                            &[
                                Operand::reg_def(dst),
                                Operand::reg_use(addr_v),
                                Operand::reg_use(src),
                            ],
                        );
                    }
                }
            }

            InstructionData::IntCompare {
                cond,
                args: [lhs, rhs],
                ..
            } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("IntCompare missing result".into()))?;
                let dst = self.regs_of(dst_val).single()?;
                let kind = map_int_cc(cond);
                let ty = self.val_type(lhs);
                if is_64bit_type(ty) {
                    let (a_lo, a_hi) = self.regs_of(lhs).pair()?;
                    let (b_lo, b_hi) = self.regs_of(rhs).pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Cmp64 { kind },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(a_lo),
                            Operand::reg_use(a_hi),
                            Operand::reg_use(b_lo),
                            Operand::reg_use(b_hi),
                        ],
                    );
                } else {
                    let signed = matches!(
                        kind,
                        IntCmpKind::Slt | IntCmpKind::Sle | IntCmpKind::Sgt | IntCmpKind::Sge
                    );
                    let lv = self.regs_of(lhs).single()?;
                    let rv = self.regs_of(rhs).single()?;
                    let lv = self.normalize_narrow(blk, ty, lv, signed);
                    let rv = self.normalize_narrow(blk, ty, rv, signed);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Cmp32 { kind },
                        &[
                            Operand::reg_def(dst),
                            Operand::reg_use(lv),
                            Operand::reg_use(rv),
                        ],
                    );
                }
            }

            InstructionData::FloatCompare {
                cond,
                args: [lhs, rhs],
                ..
            } => {
                let dst_val =
                    res0.ok_or_else(|| InternalError("FloatCompare missing result".into()))?;
                let dst = self.regs_of(dst_val);
                let cc_v = self.emit_imm32(blk, map_float_cc(cond) as u32);
                let ty = self.val_type(lhs);
                let builtin = if ty == types::F64 {
                    MipsBuiltin::F64Cmp
                } else {
                    MipsBuiltin::F32Cmp
                };
                let l_r = self.regs_of(lhs);
                let r_r = self.regs_of(rhs);
                self.emit_builtin_call(blk, builtin, &[ValRegs::Single(cc_v), l_r, r_r], Some(dst));
            }

            InstructionData::Unary { opcode, arg } => {
                let dst_val = res0.ok_or_else(|| InternalError("Unary missing result".into()))?;
                self.lower_unary(blk, opcode, arg, dst_val)?;
            }

            InstructionData::Binary {
                opcode,
                args: [lhs, rhs],
            } => {
                let dst_val = res0.ok_or_else(|| InternalError("Binary missing result".into()))?;
                self.lower_binary(blk, opcode, lhs, rhs, dst_val)?;
            }

            InstructionData::Call { func_ref, args, .. } => {
                if results.len() > 1 {
                    return Err(InternalError(format!(
                        "mips backend: multi-value Call return ({}) unsupported",
                        results.len()
                    )));
                }
                let ext_data = &self.func.dfg.ext_funcs[func_ref];
                let sig_ref = ext_data.signature;
                let target = match &ext_data.name {
                    ExternalName::User(uref) => {
                        let uname = &self.func.params.user_named_funcs()[*uref];
                        if uname.namespace == SELF_CALL_NAMESPACE && uname.index == 0 {
                            CallTargetKind::SelfCall
                        } else if uname.namespace == 0 {
                            CallTargetKind::Helper(uname.index)
                        } else {
                            return Err(InternalError(format!(
                                "mips backend: unsupported UserExternalName ({}:{})",
                                uname.namespace, uname.index
                            )));
                        }
                    }
                    other => {
                        return Err(InternalError(format!(
                            "mips backend: unsupported Call target {other:?}"
                        )));
                    }
                };
                let arg_vals: Vec<ir::Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let arg_regs = self.prepare_o32_call_args(blk, sig_ref, &arg_vals)?;
                let ret_regs = res0.map(|r| self.regs_of(r));
                self.emit_o32_call(blk, target, None, &arg_regs, ret_regs);
            }

            InstructionData::CallIndirect { sig_ref, args, .. } => {
                if results.len() > 1 {
                    return Err(InternalError(format!(
                        "mips backend: multi-value CallIndirect return ({}) unsupported",
                        results.len()
                    )));
                }
                let all_vals: Vec<ir::Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                let (&callee_val, call_args) = all_vals
                    .split_first()
                    .ok_or_else(|| InternalError("CallIndirect missing callee".into()))?;
                let callee_vreg = self.regs_of(callee_val).single()?;
                let arg_regs = self.prepare_o32_call_args(blk, sig_ref, call_args)?;
                let ret_regs = res0.map(|r| self.regs_of(r));
                self.emit_o32_call(
                    blk,
                    CallTargetKind::Indirect,
                    Some(callee_vreg),
                    &arg_regs,
                    ret_regs,
                );
            }

            InstructionData::Jump { destination, .. } => {
                let (target, args) = self.resolve_edge(false, destination, false);
                self.vcode.push_inst(blk, MipsInst::Jump { target }, &[]);
                self.vcode.blocks[blk.index()].succs.push(target);
                self.vcode.branch_args[blk.index()].push(args);
            }

            InstructionData::Brif { arg, blocks, .. } => {
                let t_clif = blocks[0].block(&self.func.dfg.value_lists);
                let f_clif = blocks[1].block(&self.func.dfg.value_lists);
                let same_target = t_clif == f_clif;
                if same_target
                    && block_call_values(self.func, blocks[0])
                        == block_call_values(self.func, blocks[1])
                {
                    let (target, args) = self.resolve_edge(false, blocks[0], false);
                    self.vcode.push_inst(blk, MipsInst::Jump { target }, &[]);
                    self.vcode.blocks[blk.index()].succs.push(target);
                    self.vcode.branch_args[blk.index()].push(args);
                    return Ok(());
                }
                // Force-split when both arms target the same CLIF block with different args
                // so `regalloc2` sees distinct successor blocks.
                let (t_blk, t_args) = self.resolve_edge(true, blocks[0], same_target);
                let (f_blk, f_args) = self.resolve_edge(true, blocks[1], same_target);

                if let Some((_, kind, lhs, rhs)) = fused_brif {
                    let lv = self.regs_of(lhs).single()?;
                    let rv = self.regs_of(rhs).single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::BranchCmp32 {
                            kind,
                            true_target: t_blk,
                            false_target: f_blk,
                        },
                        &[Operand::reg_use(lv), Operand::reg_use(rv)],
                    );
                } else {
                    let cond_ty = self.val_type(arg);
                    let cond_v = if is_64bit_type(cond_ty) {
                        let (lo, hi) = self.regs_of(arg).pair()?;
                        self.emit_alu32_bin(blk, Alu32BinOp::Or, lo, hi)
                    } else {
                        let c0 = self.regs_of(arg).single()?;
                        self.normalize_narrow(blk, cond_ty, c0, false)
                    };
                    self.vcode.push_inst(
                        blk,
                        MipsInst::BranchNz {
                            true_target: t_blk,
                            false_target: f_blk,
                        },
                        &[Operand::reg_use(cond_v)],
                    );
                }
                self.vcode.blocks[blk.index()].succs.push(t_blk);
                self.vcode.branch_args[blk.index()].push(t_args);
                self.vcode.blocks[blk.index()].succs.push(f_blk);
                self.vcode.branch_args[blk.index()].push(f_args);
            }

            InstructionData::BranchTable { arg, table, .. } => {
                let raw_idx = self.regs_of(arg).single()?;
                let idx_ty = self.val_type(arg);
                let idx_v = self.normalize_narrow(blk, idx_ty, raw_idx, false);
                let jt = &self.func.stencil.dfg.jump_tables[table];
                let default_bc = jt.default_block();
                let entries: Vec<BlockCall> = jt.as_slice().to_vec();

                // Deduplicate identical `(target_block, block_args)` edges so `regalloc2` sees a
                // clean successor list with no duplicate target blocks.
                let mut seen: AHashMap<(ir::Block, Vec<ir::Value>), RaBlock> = AHashMap::new();
                let mut resolve_jt_edge = |this: &mut Self, bc: BlockCall| -> RaBlock {
                    let key = (
                        bc.block(&this.func.dfg.value_lists),
                        block_call_values(this.func, bc),
                    );
                    if let Some(&existing) = seen.get(&key) {
                        return existing;
                    }
                    let (ra_t, ra_args) = this.resolve_edge(true, bc, true);
                    this.vcode.blocks[blk.index()].succs.push(ra_t);
                    this.vcode.branch_args[blk.index()].push(ra_args);
                    seen.insert(key, ra_t);
                    ra_t
                };

                let default_target = resolve_jt_edge(self, default_bc);
                let mut targets = Vec::with_capacity(entries.len());
                for bc in entries {
                    targets.push(resolve_jt_edge(self, bc));
                }
                self.vcode.push_inst(
                    blk,
                    MipsInst::JumpTable {
                        default_target,
                        targets,
                    },
                    &[Operand::reg_use(idx_v)],
                );
            }

            InstructionData::MultiAry {
                opcode: Opcode::Return,
                args,
            } => {
                let ret_vals: Vec<ir::Value> = args.as_slice(&self.func.dfg.value_lists).to_vec();
                if ret_vals.len() > 1 {
                    return Err(InternalError(format!(
                        "mips backend: multi-value Return ({}) unsupported",
                        ret_vals.len()
                    )));
                }
                let mut ops = Vec::with_capacity(2);
                if let Some(&rv) = ret_vals.first() {
                    let ret_ty = self.val_type(rv);
                    let ret_ext = self
                        .func
                        .signature
                        .returns
                        .first()
                        .map_or(ArgumentExtension::None, |r| r.extension);
                    match self.regs_of(rv) {
                        ValRegs::Single(mut v) => {
                            if ret_ty.bits() < 32 {
                                match ret_ext {
                                    ArgumentExtension::Sext => {
                                        v = self.normalize_narrow(blk, ret_ty, v, true);
                                    }
                                    ArgumentExtension::Uext => {
                                        v = self.normalize_narrow(blk, ret_ty, v, false);
                                    }
                                    ArgumentExtension::None => {}
                                }
                            }
                            ops.push(Operand::reg_fixed_use(v, Gpr::V0.preg()));
                        }
                        ValRegs::Pair(lo, hi) => {
                            ops.push(Operand::reg_fixed_use(lo, Gpr::V0.preg()));
                            ops.push(Operand::reg_fixed_use(hi, Gpr::V1.preg()));
                        }
                    }
                }
                self.vcode.push_inst(blk, MipsInst::Ret, &ops);
            }

            other => {
                return Err(InternalError(format!(
                    "mips backend: unsupported CLIF instruction {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn lower_unary(
        &mut self,
        blk: RaBlock,
        opcode: Opcode,
        arg: ir::Value,
        dst_val: ir::Value,
    ) -> Result<()> {
        let src_ty = self.val_type(arg);
        let dst_ty = self.val_type(dst_val);
        let src_r = self.regs_of(arg);
        let dst_r = self.regs_of(dst_val);

        match opcode {
            Opcode::Bitcast => match (src_r, dst_r) {
                (ValRegs::Single(s), ValRegs::Single(d)) => {
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
                (ValRegs::Pair(sl, sh), ValRegs::Pair(dl, dh)) => {
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(dl), Operand::reg_use(sl)],
                    );
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(dh), Operand::reg_use(sh)],
                    );
                }
                _ => {
                    return Err(InternalError(format!(
                        "mips backend: mismatched Bitcast {src_ty} -> {dst_ty}"
                    )));
                }
            },
            Opcode::Ireduce => {
                let s = src_r.low_word();
                let d = dst_r.single()?;
                self.vcode.push_inst(
                    blk,
                    MipsInst::Mov,
                    &[Operand::reg_def(d), Operand::reg_use(s)],
                );
            }
            Opcode::Uextend => {
                let s = src_r.single()?;
                let norm = self.normalize_narrow(blk, src_ty, s, false);
                match dst_r {
                    ValRegs::Single(d) => {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Mov,
                            &[Operand::reg_def(d), Operand::reg_use(norm)],
                        );
                    }
                    ValRegs::Pair(dl, dh) => {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Mov,
                            &[Operand::reg_def(dl), Operand::reg_use(norm)],
                        );
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Imm32 { val: 0 },
                            &[Operand::reg_def(dh)],
                        );
                    }
                }
            }
            Opcode::Sextend => {
                let s = src_r.single()?;
                let norm = self.normalize_narrow(blk, src_ty, s, true);
                match dst_r {
                    ValRegs::Single(d) => {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Mov,
                            &[Operand::reg_def(d), Operand::reg_use(norm)],
                        );
                    }
                    ValRegs::Pair(dl, dh) => {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Mov,
                            &[Operand::reg_def(dl), Operand::reg_use(norm)],
                        );
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Alu32Imm {
                                op: Alu32ImmOp::Sshr,
                                imm: 31,
                            },
                            &[Operand::reg_def(dh), Operand::reg_use(norm)],
                        );
                    }
                }
            }
            Opcode::Ineg => {
                if is_64bit_type(dst_ty) {
                    let zero = self.emit_imm32(blk, 0);
                    let (sl, sh) = src_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Sub64,
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_def(dh),
                            Operand::reg_use(zero),
                            Operand::reg_use(zero),
                            Operand::reg_use(sl),
                            Operand::reg_use(sh),
                        ],
                    );
                } else {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un { op: Alu32UnOp::Neg },
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
            }
            Opcode::Iabs => {
                if is_64bit_type(dst_ty) {
                    // `(x ^ (x >> 63)) - (x >> 63)`
                    let (sl, sh) = src_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    let sign = self.emit_alu32_imm(blk, Alu32ImmOp::Sshr, sh, 31);
                    let xl = self.emit_alu32_bin(blk, Alu32BinOp::Xor, sl, sign);
                    let xh = self.emit_alu32_bin(blk, Alu32BinOp::Xor, sh, sign);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Sub64,
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_def(dh),
                            Operand::reg_use(xl),
                            Operand::reg_use(xh),
                            Operand::reg_use(sign),
                            Operand::reg_use(sign),
                        ],
                    );
                } else {
                    let s = self.normalize_narrow(blk, src_ty, src_r.single()?, true);
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un { op: Alu32UnOp::Abs },
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
            }
            Opcode::Bnot => {
                if is_64bit_type(dst_ty) {
                    let (sl, sh) = src_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bnot,
                        },
                        &[Operand::reg_def(dl), Operand::reg_use(sl)],
                    );
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bnot,
                        },
                        &[Operand::reg_def(dh), Operand::reg_use(sh)],
                    );
                } else {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bnot,
                        },
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
            }
            Opcode::Bswap => match dst_ty.bits() {
                16 => {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bswap16,
                        },
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
                32 => {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bswap32,
                        },
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
                64 => {
                    let (sl, sh) = src_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bswap32,
                        },
                        &[Operand::reg_def(dl), Operand::reg_use(sh)],
                    );
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Un {
                            op: Alu32UnOp::Bswap32,
                        },
                        &[Operand::reg_def(dh), Operand::reg_use(sl)],
                    );
                }
                _ => {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(d), Operand::reg_use(s)],
                    );
                }
            },
            Opcode::Clz => {
                if is_64bit_type(src_ty) {
                    self.emit_builtin_call(blk, MipsBuiltin::Clz64, &[src_r], Some(dst_r));
                } else {
                    let s = self.normalize_narrow(blk, src_ty, src_r.single()?, false);
                    let clz32 = if src_ty.bits() < 32 {
                        let tmp = self.vcode.alloc_vreg();
                        self.emit_builtin_call(
                            blk,
                            MipsBuiltin::Clz32,
                            &[ValRegs::Single(s)],
                            Some(ValRegs::Single(tmp)),
                        );
                        self.emit_alu32_imm(blk, Alu32ImmOp::Add, tmp, -(32 - src_ty.bits() as i32))
                    } else {
                        let d = dst_r.single()?;
                        self.emit_builtin_call(
                            blk,
                            MipsBuiltin::Clz32,
                            &[ValRegs::Single(s)],
                            Some(ValRegs::Single(d)),
                        );
                        return Ok(());
                    };
                    let d = dst_r.single()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(d), Operand::reg_use(clz32)],
                    );
                }
            }
            Opcode::Ctz => {
                if is_64bit_type(src_ty) {
                    self.emit_builtin_call(blk, MipsBuiltin::Ctz64, &[src_r], Some(dst_r));
                } else {
                    let mut s = src_r.single()?;
                    if src_ty.bits() < 32 {
                        // Set bit `src_ty.bits()` so `ctz32(0)` returns `src_ty.bits()`.
                        let mask = self.normalize_narrow(blk, src_ty, s, false);
                        let sentinel = self.emit_imm32(blk, 1u32 << src_ty.bits());
                        s = self.emit_alu32_bin(blk, Alu32BinOp::Or, mask, sentinel);
                    }
                    self.emit_builtin_call(
                        blk,
                        MipsBuiltin::Ctz32,
                        &[ValRegs::Single(s)],
                        Some(dst_r),
                    );
                }
            }
            Opcode::Popcnt => {
                if is_64bit_type(src_ty) {
                    self.emit_builtin_call(blk, MipsBuiltin::Popcnt64, &[src_r], Some(dst_r));
                } else {
                    let s = self.normalize_narrow(blk, src_ty, src_r.single()?, false);
                    self.emit_builtin_call(
                        blk,
                        MipsBuiltin::Popcnt32,
                        &[ValRegs::Single(s)],
                        Some(dst_r),
                    );
                }
            }
            // Pure bit-level FP sign operations (zero FPU instructions!)
            Opcode::Fneg => {
                if dst_ty == types::F64 {
                    let (sl, sh) = src_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(dl), Operand::reg_use(sl)],
                    );
                    let mask = self.emit_imm32(blk, 0x8000_0000);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin {
                            op: Alu32BinOp::Xor,
                        },
                        &[
                            Operand::reg_def(dh),
                            Operand::reg_use(sh),
                            Operand::reg_use(mask),
                        ],
                    );
                } else {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    let mask = self.emit_imm32(blk, 0x8000_0000);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin {
                            op: Alu32BinOp::Xor,
                        },
                        &[
                            Operand::reg_def(d),
                            Operand::reg_use(s),
                            Operand::reg_use(mask),
                        ],
                    );
                }
            }
            Opcode::Fabs => {
                if dst_ty == types::F64 {
                    let (sl, sh) = src_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(dl), Operand::reg_use(sl)],
                    );
                    let mask = self.emit_imm32(blk, 0x7FFF_FFFF);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin {
                            op: Alu32BinOp::And,
                        },
                        &[
                            Operand::reg_def(dh),
                            Operand::reg_use(sh),
                            Operand::reg_use(mask),
                        ],
                    );
                } else {
                    let s = src_r.single()?;
                    let d = dst_r.single()?;
                    let mask = self.emit_imm32(blk, 0x7FFF_FFFF);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin {
                            op: Alu32BinOp::And,
                        },
                        &[
                            Operand::reg_def(d),
                            Operand::reg_use(s),
                            Operand::reg_use(mask),
                        ],
                    );
                }
            }
            Opcode::Sqrt => {
                let b = if dst_ty == types::F64 {
                    MipsBuiltin::F64Sqrt
                } else {
                    MipsBuiltin::F32Sqrt
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            Opcode::Ceil => {
                let b = if dst_ty == types::F64 {
                    MipsBuiltin::F64Ceil
                } else {
                    MipsBuiltin::F32Ceil
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            Opcode::Floor => {
                let b = if dst_ty == types::F64 {
                    MipsBuiltin::F64Floor
                } else {
                    MipsBuiltin::F32Floor
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            Opcode::Trunc => {
                let b = if dst_ty == types::F64 {
                    MipsBuiltin::F64Trunc
                } else {
                    MipsBuiltin::F32Trunc
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            Opcode::Nearest => {
                let b = if dst_ty == types::F64 {
                    MipsBuiltin::F64Nearest
                } else {
                    MipsBuiltin::F32Nearest
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            Opcode::Fpromote => {
                self.emit_builtin_call(blk, MipsBuiltin::F32ToF64, &[src_r], Some(dst_r));
            }
            Opcode::Fdemote => {
                self.emit_builtin_call(blk, MipsBuiltin::F64ToF32, &[src_r], Some(dst_r));
            }
            Opcode::FcvtFromSint => {
                let in_r = if src_ty.bits() < 32 {
                    ValRegs::Single(self.normalize_narrow(blk, src_ty, src_r.single()?, true))
                } else {
                    src_r
                };
                let b = match (src_ty.bits(), dst_ty == types::F64) {
                    (64, false) => MipsBuiltin::I64ToF32,
                    (64, true) => MipsBuiltin::I64ToF64,
                    (_, false) => MipsBuiltin::I32ToF32,
                    (_, true) => MipsBuiltin::I32ToF64,
                };
                self.emit_builtin_call(blk, b, &[in_r], Some(dst_r));
            }
            Opcode::FcvtFromUint => {
                let in_r = if src_ty.bits() < 32 {
                    ValRegs::Single(self.normalize_narrow(blk, src_ty, src_r.single()?, false))
                } else {
                    src_r
                };
                let b = match (src_ty.bits(), dst_ty == types::F64) {
                    (64, false) => MipsBuiltin::U64ToF32,
                    (64, true) => MipsBuiltin::U64ToF64,
                    (_, false) => MipsBuiltin::U32ToF32,
                    (_, true) => MipsBuiltin::U32ToF64,
                };
                self.emit_builtin_call(blk, b, &[in_r], Some(dst_r));
            }
            Opcode::FcvtToSint | Opcode::FcvtToSintSat => {
                let b = match (src_ty == types::F64, dst_ty.bits()) {
                    (false, 64) => MipsBuiltin::F32ToI64Sat,
                    (false, _) => MipsBuiltin::F32ToI32Sat,
                    (true, 64) => MipsBuiltin::F64ToI64Sat,
                    (true, _) => MipsBuiltin::F64ToI32Sat,
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            Opcode::Bmask => {
                let cond32 = if is_64bit_type(src_ty) {
                    let (sl, sh) = src_r.pair()?;
                    self.emit_alu32_bin(blk, Alu32BinOp::Or, sl, sh)
                } else {
                    let s = src_r.single()?;
                    self.normalize_narrow(blk, src_ty, s, false)
                };
                match dst_r {
                    ValRegs::Single(d) => {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Alu32Un {
                                op: Alu32UnOp::Bmask,
                            },
                            &[Operand::reg_def(d), Operand::reg_use(cond32)],
                        );
                    }
                    ValRegs::Pair(dl, dh) => {
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Alu32Un {
                                op: Alu32UnOp::Bmask,
                            },
                            &[Operand::reg_def(dl), Operand::reg_use(cond32)],
                        );
                        self.vcode.push_inst(
                            blk,
                            MipsInst::Mov,
                            &[Operand::reg_def(dh), Operand::reg_use(dl)],
                        );
                    }
                }
            }
            Opcode::FcvtToUint | Opcode::FcvtToUintSat => {
                let b = match (src_ty == types::F64, dst_ty.bits()) {
                    (false, 64) => MipsBuiltin::F32ToU64Sat,
                    (false, _) => MipsBuiltin::F32ToU32Sat,
                    (true, 64) => MipsBuiltin::F64ToU64Sat,
                    (true, _) => MipsBuiltin::F64ToU32Sat,
                };
                self.emit_builtin_call(blk, b, &[src_r], Some(dst_r));
            }
            _ => {
                return Err(InternalError(format!(
                    "mips backend: unsupported Unary opcode {opcode} ({src_ty} -> {dst_ty})"
                )));
            }
        }
        Ok(())
    }

    fn lower_binary(
        &mut self,
        blk: RaBlock,
        opcode: Opcode,
        lhs: ir::Value,
        rhs: ir::Value,
        dst_val: ir::Value,
    ) -> Result<()> {
        let ty = self.val_type(dst_val);

        // Immediate fast paths for 32-bit ALU/shifts & 64-bit constant shifts.
        if let Some((_, imm64)) = self.const_int_def(rhs) {
            if !is_64bit_type(ty) && ty.is_int() {
                let imm32 = imm64 as i32;
                let lv = self.regs_of(lhs).single()?;
                let dst = self.regs_of(dst_val).single()?;
                let shift_mask = (ty.bits() as i32 - 1).max(0);
                let imm_op = match opcode {
                    Opcode::Iadd if (-32768..=32767).contains(&imm32) => {
                        Some((Alu32ImmOp::Add, imm32))
                    }
                    Opcode::Isub if (-32767..=32768).contains(&imm32) => {
                        Some((Alu32ImmOp::Add, -imm32))
                    }
                    Opcode::Band if (0..=65535).contains(&imm32) => Some((Alu32ImmOp::And, imm32)),
                    Opcode::Bor if (0..=65535).contains(&imm32) => Some((Alu32ImmOp::Or, imm32)),
                    Opcode::Bxor if (0..=65535).contains(&imm32) => Some((Alu32ImmOp::Xor, imm32)),
                    Opcode::Ishl => Some((Alu32ImmOp::Shl, imm32 & shift_mask)),
                    Opcode::Ushr => Some((Alu32ImmOp::Ushr, imm32 & shift_mask)),
                    Opcode::Sshr => Some((Alu32ImmOp::Sshr, imm32 & shift_mask)),
                    Opcode::Rotl if ty.bits() == 32 => Some((Alu32ImmOp::Rotl, imm32 & 31)),
                    Opcode::Rotr if ty.bits() == 32 => Some((Alu32ImmOp::Rotr, imm32 & 31)),
                    _ => None,
                };
                if let Some((op, k)) = imm_op {
                    let lv = if matches!(opcode, Opcode::Ushr) && ty.bits() < 32 {
                        self.normalize_narrow(blk, ty, lv, false)
                    } else if matches!(opcode, Opcode::Sshr) && ty.bits() < 32 {
                        self.normalize_narrow(blk, ty, lv, true)
                    } else {
                        lv
                    };
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Imm { op, imm: k },
                        &[Operand::reg_def(dst), Operand::reg_use(lv)],
                    );
                    return Ok(());
                }
            } else if ty == types::I64
                && matches!(
                    opcode,
                    Opcode::Ishl | Opcode::Ushr | Opcode::Sshr | Opcode::Rotl | Opcode::Rotr
                )
            {
                let (al, ah) = self.regs_of(lhs).pair()?;
                let (dl, dh) = self.regs_of(dst_val).pair()?;
                let kind = match opcode {
                    Opcode::Ishl => Shift64Kind::Shl,
                    Opcode::Ushr => Shift64Kind::Ushr,
                    Opcode::Sshr => Shift64Kind::Sshr,
                    Opcode::Rotl => Shift64Kind::Rotl,
                    _ => Shift64Kind::Rotr,
                };
                self.vcode.push_inst(
                    blk,
                    MipsInst::Shift64Imm {
                        kind,
                        amt: (imm64 as u8) & 63,
                    },
                    &[
                        Operand::reg_def(dl),
                        Operand::reg_def(dh),
                        Operand::reg_use(al),
                        Operand::reg_use(ah),
                    ],
                );
                return Ok(());
            }
        }

        let lhs_r = self.regs_of(lhs);
        let rhs_r = self.regs_of(rhs);
        self.lower_binary_regs(blk, opcode, ty, lhs_r, rhs_r, dst_val)
    }

    fn lower_binary_regs(
        &mut self,
        blk: RaBlock,
        opcode: Opcode,
        ty: Type,
        lhs_r: ValRegs,
        rhs_r: ValRegs,
        dst_val: ir::Value,
    ) -> Result<()> {
        let dst_r = self.regs_of(dst_val);

        // Soft-float binary ops
        if ty.is_float() {
            let is_f64 = ty == types::F64;
            if opcode == Opcode::Fcopysign {
                let sign_mask = self.emit_imm32(blk, 0x8000_0000);
                let mag_mask = self.emit_imm32(blk, 0x7FFF_FFFF);
                if is_f64 {
                    let (al, ah) = lhs_r.pair()?;
                    let (_, bh) = rhs_r.pair()?;
                    let (dl, dh) = dst_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(dl), Operand::reg_use(al)],
                    );
                    let mag = self.emit_alu32_bin(blk, Alu32BinOp::And, ah, mag_mask);
                    let sgn = self.emit_alu32_bin(blk, Alu32BinOp::And, bh, sign_mask);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin { op: Alu32BinOp::Or },
                        &[
                            Operand::reg_def(dh),
                            Operand::reg_use(mag),
                            Operand::reg_use(sgn),
                        ],
                    );
                } else {
                    let a = lhs_r.single()?;
                    let b = rhs_r.single()?;
                    let d = dst_r.single()?;
                    let mag = self.emit_alu32_bin(blk, Alu32BinOp::And, a, mag_mask);
                    let sgn = self.emit_alu32_bin(blk, Alu32BinOp::And, b, sign_mask);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin { op: Alu32BinOp::Or },
                        &[
                            Operand::reg_def(d),
                            Operand::reg_use(mag),
                            Operand::reg_use(sgn),
                        ],
                    );
                }
                return Ok(());
            }
            let builtin = match (opcode, is_f64) {
                (Opcode::Fadd, false) => MipsBuiltin::F32Add,
                (Opcode::Fadd, true) => MipsBuiltin::F64Add,
                (Opcode::Fsub, false) => MipsBuiltin::F32Sub,
                (Opcode::Fsub, true) => MipsBuiltin::F64Sub,
                (Opcode::Fmul, false) => MipsBuiltin::F32Mul,
                (Opcode::Fmul, true) => MipsBuiltin::F64Mul,
                (Opcode::Fdiv, false) => MipsBuiltin::F32Div,
                (Opcode::Fdiv, true) => MipsBuiltin::F64Div,
                (Opcode::Fmin, false) => MipsBuiltin::F32Min,
                (Opcode::Fmin, true) => MipsBuiltin::F64Min,
                (Opcode::Fmax, false) => MipsBuiltin::F32Max,
                (Opcode::Fmax, true) => MipsBuiltin::F64Max,
                _ => {
                    return Err(InternalError(format!(
                        "mips backend: unsupported FP binary opcode {opcode} ({ty})"
                    )));
                }
            };
            self.emit_builtin_call(blk, builtin, &[lhs_r, rhs_r], Some(dst_r));
            return Ok(());
        }

        // 64-bit integer binary ops
        if is_64bit_type(ty) {
            let (al, ah) = lhs_r.pair()?;
            let (dl, dh) = dst_r.pair()?;
            match opcode {
                Opcode::Iadd => {
                    let (bl, bh) = rhs_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Add64,
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_def(dh),
                            Operand::reg_use(al),
                            Operand::reg_use(ah),
                            Operand::reg_use(bl),
                            Operand::reg_use(bh),
                        ],
                    );
                }
                Opcode::Isub => {
                    let (bl, bh) = rhs_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Sub64,
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_def(dh),
                            Operand::reg_use(al),
                            Operand::reg_use(ah),
                            Operand::reg_use(bl),
                            Operand::reg_use(bh),
                        ],
                    );
                }
                Opcode::Imul => {
                    let (bl, bh) = rhs_r.pair()?;
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mul64,
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_def(dh),
                            Operand::reg_use(al),
                            Operand::reg_use(ah),
                            Operand::reg_use(bl),
                            Operand::reg_use(bh),
                        ],
                    );
                }
                Opcode::Smulhi => {
                    self.emit_builtin_call(
                        blk,
                        MipsBuiltin::Smulhi64,
                        &[lhs_r, rhs_r],
                        Some(dst_r),
                    );
                }
                Opcode::Umulhi => {
                    self.emit_builtin_call(
                        blk,
                        MipsBuiltin::Umulhi64,
                        &[lhs_r, rhs_r],
                        Some(dst_r),
                    );
                }
                Opcode::Sdiv => {
                    self.emit_builtin_call(blk, MipsBuiltin::Sdiv64, &[lhs_r, rhs_r], Some(dst_r));
                }
                Opcode::Udiv => {
                    self.emit_builtin_call(blk, MipsBuiltin::Udiv64, &[lhs_r, rhs_r], Some(dst_r));
                }
                Opcode::Srem => {
                    self.emit_builtin_call(blk, MipsBuiltin::Srem64, &[lhs_r, rhs_r], Some(dst_r));
                }
                Opcode::Urem => {
                    self.emit_builtin_call(blk, MipsBuiltin::Urem64, &[lhs_r, rhs_r], Some(dst_r));
                }
                Opcode::Band | Opcode::Bor | Opcode::Bxor => {
                    let (bl, bh) = rhs_r.pair()?;
                    let op = match opcode {
                        Opcode::Band => Alu32BinOp::And,
                        Opcode::Bor => Alu32BinOp::Or,
                        _ => Alu32BinOp::Xor,
                    };
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin { op },
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_use(al),
                            Operand::reg_use(bl),
                        ],
                    );
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Bin { op },
                        &[
                            Operand::reg_def(dh),
                            Operand::reg_use(ah),
                            Operand::reg_use(bh),
                        ],
                    );
                }
                Opcode::Ishl | Opcode::Ushr | Opcode::Sshr | Opcode::Rotl | Opcode::Rotr => {
                    let sh = rhs_r.low_word();
                    let kind = match opcode {
                        Opcode::Ishl => Shift64Kind::Shl,
                        Opcode::Ushr => Shift64Kind::Ushr,
                        Opcode::Sshr => Shift64Kind::Sshr,
                        Opcode::Rotl => Shift64Kind::Rotl,
                        _ => Shift64Kind::Rotr,
                    };
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Shift64 { kind },
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_def(dh),
                            Operand::reg_use(al),
                            Operand::reg_use(ah),
                            Operand::reg_use(sh),
                        ],
                    );
                }
                Opcode::Smin | Opcode::Smax | Opcode::Umin | Opcode::Umax => {
                    let (bl, bh) = rhs_r.pair()?;
                    let kind = match opcode {
                        Opcode::Smin => IntCmpKind::Slt,
                        Opcode::Smax => IntCmpKind::Sgt,
                        Opcode::Umin => IntCmpKind::Ult,
                        _ => IntCmpKind::Ugt,
                    };
                    let cond = self.vcode.alloc_vreg();
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Cmp64 { kind },
                        &[
                            Operand::reg_def(cond),
                            Operand::reg_use(al),
                            Operand::reg_use(ah),
                            Operand::reg_use(bl),
                            Operand::reg_use(bh),
                        ],
                    );
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Select32,
                        &[
                            Operand::reg_def(dl),
                            Operand::reg_use(cond),
                            Operand::reg_use(al),
                            Operand::reg_use(bl),
                        ],
                    );
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Select32,
                        &[
                            Operand::reg_def(dh),
                            Operand::reg_use(cond),
                            Operand::reg_use(ah),
                            Operand::reg_use(bh),
                        ],
                    );
                }
                _ => {
                    return Err(InternalError(format!(
                        "mips backend: unsupported 64-bit integer binary opcode {opcode}"
                    )));
                }
            }
            return Ok(());
        }

        // 32-bit (and sub-word) integer binary ops
        let mut lv = lhs_r.single()?;
        let mut rv = if matches!(
            opcode,
            Opcode::Ishl | Opcode::Ushr | Opcode::Sshr | Opcode::Rotl | Opcode::Rotr
        ) {
            rhs_r.low_word()
        } else {
            rhs_r.single()?
        };
        let d = dst_r.single()?;
        if ty.bits() < 32 {
            let bits = ty.bits() as i32;
            let shift_mask = bits - 1;
            match opcode {
                Opcode::Ishl => {
                    rv = self.emit_alu32_imm(blk, Alu32ImmOp::And, rv, shift_mask);
                }
                Opcode::Ushr => {
                    lv = self.normalize_narrow(blk, ty, lv, false);
                    rv = self.emit_alu32_imm(blk, Alu32ImmOp::And, rv, shift_mask);
                }
                Opcode::Sshr => {
                    lv = self.normalize_narrow(blk, ty, lv, true);
                    rv = self.emit_alu32_imm(blk, Alu32ImmOp::And, rv, shift_mask);
                }
                Opcode::Rotl | Opcode::Rotr => {
                    lv = self.normalize_narrow(blk, ty, lv, false);
                    let sh = self.emit_alu32_imm(blk, Alu32ImmOp::And, rv, shift_mask);
                    let bits_v = self.emit_imm32(blk, bits as u32);
                    let diff = self.emit_alu32_bin(blk, Alu32BinOp::Sub, bits_v, sh);
                    let inv = self.emit_alu32_imm(blk, Alu32ImmOp::And, diff, shift_mask);
                    let (a_op, b_op) = if opcode == Opcode::Rotl {
                        (Alu32BinOp::Shl, Alu32BinOp::Ushr)
                    } else {
                        (Alu32BinOp::Ushr, Alu32BinOp::Shl)
                    };
                    let part_a = self.emit_alu32_bin(blk, a_op, lv, sh);
                    let part_b = self.emit_alu32_bin(blk, b_op, lv, inv);
                    let comb = self.emit_alu32_bin(blk, Alu32BinOp::Or, part_a, part_b);
                    let masked = self.normalize_narrow(blk, ty, comb, false);
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Mov,
                        &[Operand::reg_def(d), Operand::reg_use(masked)],
                    );
                    return Ok(());
                }
                Opcode::Smulhi | Opcode::Umulhi => {
                    let signed = opcode == Opcode::Smulhi;
                    lv = self.normalize_narrow(blk, ty, lv, signed);
                    rv = self.normalize_narrow(blk, ty, rv, signed);
                    let prod = self.emit_alu32_bin(blk, Alu32BinOp::Mul, lv, rv);
                    let shift_op = if signed {
                        Alu32ImmOp::Sshr
                    } else {
                        Alu32ImmOp::Ushr
                    };
                    self.vcode.push_inst(
                        blk,
                        MipsInst::Alu32Imm {
                            op: shift_op,
                            imm: bits,
                        },
                        &[Operand::reg_def(d), Operand::reg_use(prod)],
                    );
                    return Ok(());
                }
                Opcode::Udiv | Opcode::Urem | Opcode::Umin | Opcode::Umax => {
                    lv = self.normalize_narrow(blk, ty, lv, false);
                    rv = self.normalize_narrow(blk, ty, rv, false);
                }
                Opcode::Sdiv | Opcode::Srem | Opcode::Smin | Opcode::Smax => {
                    lv = self.normalize_narrow(blk, ty, lv, true);
                    rv = self.normalize_narrow(blk, ty, rv, true);
                }
                _ => {}
            }
        }
        let op = match opcode {
            Opcode::Iadd => Alu32BinOp::Add,
            Opcode::Isub => Alu32BinOp::Sub,
            Opcode::Imul => Alu32BinOp::Mul,
            Opcode::Smulhi => Alu32BinOp::Smulhi,
            Opcode::Umulhi => Alu32BinOp::Umulhi,
            Opcode::Sdiv => Alu32BinOp::Sdiv,
            Opcode::Udiv => Alu32BinOp::Udiv,
            Opcode::Srem => Alu32BinOp::Srem,
            Opcode::Urem => Alu32BinOp::Urem,
            Opcode::Band => Alu32BinOp::And,
            Opcode::Bor => Alu32BinOp::Or,
            Opcode::Bxor => Alu32BinOp::Xor,
            Opcode::Ishl => Alu32BinOp::Shl,
            Opcode::Ushr => Alu32BinOp::Ushr,
            Opcode::Sshr => Alu32BinOp::Sshr,
            Opcode::Rotl => Alu32BinOp::Rotl,
            Opcode::Rotr => Alu32BinOp::Rotr,
            Opcode::Smin => Alu32BinOp::Smin,
            Opcode::Smax => Alu32BinOp::Smax,
            Opcode::Umin => Alu32BinOp::Umin,
            Opcode::Umax => Alu32BinOp::Umax,
            _ => {
                return Err(InternalError(format!(
                    "mips backend: unsupported 32-bit binary opcode {opcode} ({ty})"
                )));
            }
        };
        self.vcode.push_inst(
            blk,
            MipsInst::Alu32Bin { op },
            &[
                Operand::reg_def(d),
                Operand::reg_use(lv),
                Operand::reg_use(rv),
            ],
        );
        Ok(())
    }
}

/// Lowers an optimized Cranelift [`Function`] into register-allocatable [`MipsVCode`].
///
/// # Errors
/// Returns an error if an unsupported CLIF opcode or type is encountered.
pub(crate) fn lower_clif_to_vcode(func: &Function) -> Result<MipsVCode> {
    let reachable = collect_reachable_blocks(func);
    let lowerer = Lowerer::new(func, &reachable)?;
    lowerer.lower_all(&reachable)
}
