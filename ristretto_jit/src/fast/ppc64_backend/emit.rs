//! Physical-register `PowerPC64` big-endian machine code emitter (`ELFv1` + `ELFv2`, Power ISA 2.02
//! + VMX/`AltiVec`).

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "low-level PowerPC64 machine-code emitter manipulates dense indexed tables and fixed-width immediates"
)]

use super::encode::{BranchCond, CodeSink};
use super::regs::{Fpr, Gpr, Vr};
use super::schedule::{analyze_ppe_machine_code, schedule_straight_line_run};
use super::vcode::{
    AluBinOp, AluImmOp, AluUnOp, AtomicOrdering, AtomicRmwKind, CallTargetKind, FloatCmpKind,
    FpBinOp, FpUnOp, IntCmpKind, LoadKind, Ppc64Inst, Ppc64VCode, StoreKind, VecBinOp, VecLane,
    VecShiftOp, VecUnOp, alloc_fpr, alloc_gpr, alloc_vr,
};
use super::{CompiledPpc64Code, Ppc64Abi, Ppc64Reloc, Ppc64RelocKind};
use crate::Error::InternalError;
use crate::Result;
use regalloc2::{Allocation, Block, Edit, Inst, InstOrEdit, Output, PReg, RegClass};

/// Frame layout computed once after `regalloc2` finishes.
struct FrameLayout {
    abi: Ppc64Abi,
    frame_size: i32,
    save_lr: bool,
    save_toc: bool,
    toc_save_off: i32,
    incoming_stack_base: i32,
    outgoing_stack_base: i32,
    slot_offsets: Vec<i32>,
    fp_scratch_off: i32,
    vec_scratch_off: i32,
    spill_base: i32,
    saved_gprs: Vec<(Gpr, i32)>,
    saved_fprs: Vec<(Fpr, i32)>,
    saved_vrs: Vec<(Vr, i32)>,
}

impl FrameLayout {
    fn compute(vcode: &Ppc64VCode, output: &Output, abi: Ppc64Abi) -> Self {
        let mut used_int_regs = [false; 32];
        let mut used_fp_regs = [false; 32];
        let mut used_vec_regs = [false; 32];

        let mut mark_preg = |preg: PReg| {
            let hw = preg.hw_enc();
            match preg.class() {
                RegClass::Int => {
                    if let Ok(hw_u8) = u8::try_from(hw)
                        && hw < 32
                        && Gpr(hw_u8).is_callee_saved()
                        && let Some(slot) = used_int_regs.get_mut(hw)
                    {
                        *slot = true;
                    }
                }
                RegClass::Float => {
                    if let Ok(hw_u8) = u8::try_from(hw)
                        && hw < 32
                        && Fpr(hw_u8).is_callee_saved()
                        && let Some(slot) = used_fp_regs.get_mut(hw)
                    {
                        *slot = true;
                    }
                }
                RegClass::Vector => {
                    if let Ok(hw_u8) = u8::try_from(hw)
                        && hw < 32
                        && Vr(hw_u8).is_callee_saved()
                        && let Some(slot) = used_vec_regs.get_mut(hw)
                    {
                        *slot = true;
                    }
                }
            }
        };

        for &alloc in &output.allocs {
            if let Some(preg) = alloc.as_reg() {
                mark_preg(preg);
            }
        }
        for (_, edit) in &output.edits {
            let Edit::Move { from, to } = edit;
            if let Some(p) = from.as_reg() {
                mark_preg(p);
            }
            if let Some(p) = to.as_reg() {
                mark_preg(p);
            }
        }

        // Check if any instruction needs `bcl_get_pc` (which writes LR).
        let uses_pc_rel = vcode.insts.iter().any(|inst| {
            matches!(
                inst,
                Ppc64Inst::FloatConst { .. }
                    | Ppc64Inst::VecConst { .. }
                    | Ppc64Inst::JumpTable { .. }
            )
        });

        let saved_int_list: Vec<Gpr> = (14..=31u8)
            .filter(|&r| used_int_regs.get(usize::from(r)).copied().unwrap_or(false))
            .map(Gpr)
            .collect();
        let saved_fp_list: Vec<Fpr> = (14..=31u8)
            .filter(|&f| used_fp_regs.get(usize::from(f)).copied().unwrap_or(false))
            .map(Fpr)
            .collect();
        let saved_vec_list: Vec<Vr> = (20..=31u8)
            .filter(|&v| used_vec_regs.get(usize::from(v)).copied().unwrap_or(false))
            .map(Vr)
            .collect();

        let save_lr = vcode.has_calls || uses_pc_rel;
        let save_toc = vcode.has_calls;
        let needs_frame = save_lr
            || !vcode.stack_slots.is_empty()
            || output.num_spillslots > 0
            || vcode.needs_fp_int_scratch
            || vcode.needs_vec_scratch
            || !saved_int_list.is_empty()
            || !saved_fp_list.is_empty()
            || !saved_vec_list.is_empty();

        let toc_save_off = match abi {
            Ppc64Abi::ElfV1 => 40,
            Ppc64Abi::ElfV2 => 24,
        };
        let incoming_stack_base = match abi {
            Ppc64Abi::ElfV1 => 112,
            Ppc64Abi::ElfV2 => 96,
        };
        let outgoing_stack_base = incoming_stack_base;

        if !needs_frame {
            return Self {
                abi,
                frame_size: 0,
                save_lr: false,
                save_toc: false,
                toc_save_off,
                incoming_stack_base,
                outgoing_stack_base,
                slot_offsets: Vec::new(),
                fp_scratch_off: 0,
                vec_scratch_off: 0,
                spill_base: 0,
                saved_gprs: Vec::new(),
                saved_fprs: Vec::new(),
                saved_vrs: Vec::new(),
            };
        }

        let align_up = |v: i32, a: i32| (v + (a - 1)) & !(a - 1);

        // Header + parameter save area.
        let mut cursor = match abi {
            Ppc64Abi::ElfV1 => {
                if vcode.has_calls {
                    112 + i32::try_from(vcode.max_outgoing_stack_args * 8).unwrap_or(0)
                } else {
                    48
                }
            }
            Ppc64Abi::ElfV2 => {
                if vcode.max_outgoing_stack_args > 0 {
                    96 + i32::try_from(vcode.max_outgoing_stack_args * 8).unwrap_or(0)
                } else {
                    32
                }
            }
        };

        // Explicit CLIF stack slots.
        let mut slot_offsets = Vec::with_capacity(vcode.stack_slots.len());
        for slot in &vcode.stack_slots {
            let align = (1i32 << slot.align_shift.clamp(3, 6)).max(8);
            cursor = align_up(cursor, align);
            slot_offsets.push(cursor);
            cursor += i32::try_from(slot.size).unwrap_or(0);
        }

        // Dedicated 16-byte FP/Int scratch slot (separate from spills to avoid Cell PPE LHS stalls).
        let fp_scratch_off = if vcode.needs_fp_int_scratch {
            cursor = align_up(cursor, 16);
            let off = cursor;
            cursor += 16;
            off
        } else {
            0
        };

        // Dedicated 32-byte aligned VMX scratch slot (for splat/extract/insert/i64x2/f64x2).
        let vec_scratch_off = if vcode.needs_vec_scratch {
            cursor = align_up(cursor, 16);
            let off = cursor;
            cursor += 32;
            off
        } else {
            0
        };

        // `regalloc2` spill slots (16-byte aligned base so 2-slot vector spills are 16-byte aligned).
        cursor = align_up(cursor, 16);
        let spill_base = cursor;
        cursor += i32::try_from(output.num_spillslots * 8).unwrap_or(0);

        // Callee-saved VRs (16-byte aligned).
        let mut saved_vec_regs = Vec::with_capacity(saved_vec_list.len());
        if !saved_vec_list.is_empty() {
            cursor = align_up(cursor, 16);
            for vr in saved_vec_list {
                saved_vec_regs.push((vr, cursor));
                cursor += 16;
            }
        }

        // Callee-saved FPRs.
        let mut saved_fp_regs = Vec::with_capacity(saved_fp_list.len());
        if !saved_fp_list.is_empty() {
            cursor = align_up(cursor, 8);
            for fpr in saved_fp_list {
                saved_fp_regs.push((fpr, cursor));
                cursor += 8;
            }
        }

        // Callee-saved GPRs.
        let mut saved_int_regs = Vec::with_capacity(saved_int_list.len());
        if !saved_int_list.is_empty() {
            cursor = align_up(cursor, 8);
            for gpr in saved_int_list {
                saved_int_regs.push((gpr, cursor));
                cursor += 8;
            }
        }

        let frame_size = align_up(cursor, 16);
        Self {
            abi,
            frame_size,
            save_lr,
            save_toc,
            toc_save_off,
            incoming_stack_base,
            outgoing_stack_base,
            slot_offsets,
            fp_scratch_off,
            vec_scratch_off,
            spill_base,
            saved_gprs: saved_int_regs,
            saved_fprs: saved_fp_regs,
            saved_vrs: saved_vec_regs,
        }
    }

    #[inline]
    fn spill_offset(&self, slot: regalloc2::SpillSlot) -> i32 {
        self.spill_base + i32::try_from(slot.index() * 8).unwrap_or(0)
    }
}

/// Pending branch fixup resolved once all basic blocks are emitted.
struct BranchFixup {
    /// Byte offset of the branch instruction (`b` or `bc`).
    offset: usize,
    target: Block,
    /// `None` = unconditional `b`, `Some((cond, likely))` = conditional `bc`.
    cond: Option<(BranchCond, Option<bool>)>,
}

/// Pending PC-relative address fixup (`addis r11, r11, hi; addi r11, r11, lo`) pointing to a
/// trailing constant pool entry or jump table.
struct PoolFixup {
    /// Byte offset of the `mflr r11` instruction (= the address captured by `bcl 20, 31, $+4`).
    pc_base: usize,
    /// Byte offset of the `addis r11, r11, 0; addi r11, r11, 0` pair.
    patch_at: usize,
    /// Index into `pool_entries` or `jump_tables`.
    target: PoolTarget,
}

enum PoolTarget {
    Const4(usize),
    Const8(usize),
    Const16(usize),
    JumpTable(usize),
}

struct JumpTableRecord {
    targets: Vec<Block>,
}

struct Emitter<'a> {
    vcode: &'a Ppc64VCode,
    output: &'a Output,
    layout: FrameLayout,
    sink: CodeSink,
    relocs: Vec<Ppc64Reloc>,
    block_offsets: Vec<usize>,
    branch_fixups: Vec<BranchFixup>,
    pool_fixups: Vec<PoolFixup>,
    const4_pool: Vec<u32>,
    const8_pool: Vec<u64>,
    const16_pool: Vec<[u8; 16]>,
    jump_tables: Vec<JumpTableRecord>,
    /// Use 2-instruction long conditional branches (`bc !cond, +8; b target`) for large functions
    /// whose code may exceed `bc`'s ±32 KiB signed 16-bit displacement.
    use_long_cond_branches: bool,
}

impl<'a> Emitter<'a> {
    fn new(
        vcode: &'a Ppc64VCode,
        output: &'a Output,
        abi: Ppc64Abi,
        use_long_cond_branches: bool,
    ) -> Self {
        let layout = FrameLayout::compute(vcode, output, abi);
        let est_bytes = vcode.insts.len().saturating_mul(16).max(64);
        Self {
            vcode,
            output,
            layout,
            sink: CodeSink::with_capacity(est_bytes),
            relocs: Vec::new(),
            block_offsets: vec![0; vcode.blocks.len()],
            branch_fixups: Vec::new(),
            pool_fixups: Vec::new(),
            const4_pool: Vec::new(),
            const8_pool: Vec::new(),
            const16_pool: Vec::new(),
            jump_tables: Vec::new(),
            use_long_cond_branches,
        }
    }

    /// Emits `dst = base + offset` safely for any 32-bit `offset`, using `r0` as temp if needed.
    fn emit_add_offset(&mut self, dst: Gpr, base: Gpr, offset: i32) {
        if offset == 0 {
            self.sink.mr(dst, base);
        } else if let Ok(imm16) = i16::try_from(offset) {
            self.sink.addi(dst, base, imm16);
        } else if let Some(hi32) = offset.checked_sub(i32::from(offset as i16)) {
            let lo = offset as i16;
            let hi = (hi32 >> 16) as i16;
            self.sink.addis(dst, base, hi);
            if lo != 0 {
                self.sink.addi(dst, dst, lo);
            }
        } else if dst != base {
            // `offset` is in `0x7FFF_8000..=0x7FFF_FFFF`: `offset - (offset as i16)` overflows
            // `i32` (`+0x8000_0000`), where `addis -32768` would sign-extend and subtract 2^31.
            self.sink.load_imm64(dst, i64::from(offset).cast_unsigned());
            self.sink.add(dst, base, dst);
        } else {
            self.sink
                .load_imm64(Gpr::R0, i64::from(offset).cast_unsigned());
            self.sink.add(dst, base, Gpr::R0);
        }
    }

    /// Emits a `ld` from `base + offset`, handling arbitrary 32-bit offsets via `r11`.
    fn emit_ld_off(&mut self, dst: Gpr, base: Gpr, offset: i32) {
        if offset.trailing_zeros() >= 2
            && let Ok(ds) = i16::try_from(offset)
        {
            self.sink.ld(dst, ds, base);
        } else {
            self.emit_add_offset(Gpr::R11, base, offset);
            self.sink.ld(dst, 0, Gpr::R11);
        }
    }

    /// Emits a `std` to `base + offset`, handling arbitrary 32-bit offsets via `r11`.
    fn emit_std_off(&mut self, src: Gpr, base: Gpr, offset: i32) {
        if offset.trailing_zeros() >= 2
            && let Ok(ds) = i16::try_from(offset)
        {
            self.sink.std(src, ds, base);
        } else {
            self.emit_add_offset(Gpr::R11, base, offset);
            self.sink.std(src, 0, Gpr::R11);
        }
    }

    fn emit_lfd_off(&mut self, dst: Fpr, base: Gpr, offset: i32) {
        if let Ok(d) = i16::try_from(offset) {
            self.sink.lfd(dst, d, base);
        } else {
            self.emit_add_offset(Gpr::R11, base, offset);
            self.sink.lfd(dst, 0, Gpr::R11);
        }
    }

    fn emit_stfd_off(&mut self, src: Fpr, base: Gpr, offset: i32) {
        if let Ok(d) = i16::try_from(offset) {
            self.sink.stfd(src, d, base);
        } else {
            self.emit_add_offset(Gpr::R11, base, offset);
            self.sink.stfd(src, 0, Gpr::R11);
        }
    }

    fn emit_lvx_sp(&mut self, dst: Vr, sp_offset: i32) {
        self.sink
            .load_imm64(Gpr::R11, i64::from(sp_offset).cast_unsigned());
        self.sink.lvx(dst, Gpr::SP, Gpr::R11);
    }

    fn emit_stvx_sp(&mut self, src: Vr, sp_offset: i32) {
        self.sink
            .load_imm64(Gpr::R11, i64::from(sp_offset).cast_unsigned());
        self.sink.stvx(src, Gpr::SP, Gpr::R11);
    }

    /// Emits `bcl 20, 31, $+4; mflr r11; addis r11, r11, 0; addi r11, r11, 0` leaving the
    /// address of `target` in `r11`.
    fn emit_pool_addr_in_r11(&mut self, target: PoolTarget) {
        self.sink.bcl_get_pc();
        let pc_base = self.sink.len();
        self.sink.mflr(Gpr::R11);
        let patch_at = self.sink.len();
        self.sink.addis(Gpr::R11, Gpr::R11, 0);
        self.sink.addi(Gpr::R11, Gpr::R11, 0);
        self.pool_fixups.push(PoolFixup {
            pc_base,
            patch_at,
            target,
        });
    }

    fn intern_const4(&mut self, bits: u32) -> usize {
        if let Some(pos) = self.const4_pool.iter().position(|&b| b == bits) {
            return pos;
        }
        let idx = self.const4_pool.len();
        self.const4_pool.push(bits);
        idx
    }

    fn intern_const8(&mut self, bits: u64) -> usize {
        if let Some(pos) = self.const8_pool.iter().position(|&b| b == bits) {
            return pos;
        }
        let idx = self.const8_pool.len();
        self.const8_pool.push(bits);
        idx
    }

    fn intern_const16(&mut self, bytes: [u8; 16]) -> usize {
        if let Some(pos) = self.const16_pool.iter().position(|&b| b == bytes) {
            return pos;
        }
        let idx = self.const16_pool.len();
        self.const16_pool.push(bytes);
        idx
    }

    fn emit_prologue(&mut self) {
        if self.layout.frame_size == 0 {
            return;
        }
        if self.layout.save_lr {
            self.sink.mflr(Gpr::R0);
            self.sink.std(Gpr::R0, 16, Gpr::SP);
        }
        let neg_frame = -self.layout.frame_size;
        if let Ok(ds) = i16::try_from(neg_frame) {
            self.sink.stdu(Gpr::SP, ds, Gpr::SP);
        } else {
            self.sink
                .load_imm64(Gpr::R0, i64::from(neg_frame).cast_unsigned());
            self.sink.stdux(Gpr::SP, Gpr::SP, Gpr::R0);
        }
        if self.layout.save_toc {
            self.emit_std_off(Gpr::TOC, Gpr::SP, self.layout.toc_save_off);
        }
        let int_saves = self.layout.saved_gprs.clone();
        for (gpr, off) in int_saves {
            self.emit_std_off(gpr, Gpr::SP, off);
        }
        let fp_saves = self.layout.saved_fprs.clone();
        for (fpr, off) in fp_saves {
            self.emit_stfd_off(fpr, Gpr::SP, off);
        }
        let vec_saves = self.layout.saved_vrs.clone();
        for (vr, off) in vec_saves {
            self.emit_stvx_sp(vr, off);
        }
    }

    fn emit_epilogue(&mut self) {
        if self.layout.frame_size > 0 {
            let vec_restores = self.layout.saved_vrs.clone();
            for (vr, off) in vec_restores {
                self.emit_lvx_sp(vr, off);
            }
            let fp_restores = self.layout.saved_fprs.clone();
            for (fpr, off) in fp_restores {
                self.emit_lfd_off(fpr, Gpr::SP, off);
            }
            let int_restores = self.layout.saved_gprs.clone();
            for (gpr, off) in int_restores {
                self.emit_ld_off(gpr, Gpr::SP, off);
            }
            if self.layout.save_toc {
                self.emit_ld_off(Gpr::TOC, Gpr::SP, self.layout.toc_save_off);
            }
            // Pop stack frame in 1 instruction using the saved back-chain at `0(r1)`.
            self.sink.ld(Gpr::SP, 0, Gpr::SP);
            if self.layout.save_lr {
                self.sink.ld(Gpr::R0, 16, Gpr::SP);
                self.sink.mtlr(Gpr::R0);
            }
        }
        self.sink.blr();
    }

    fn emit_edit(&mut self, edit: &Edit) -> Result<()> {
        let Edit::Move { from, to } = *edit;
        if from == to {
            return Ok(());
        }
        match (from.as_reg(), to.as_reg()) {
            (Some(src_p), Some(dst_p)) => match src_p.class() {
                RegClass::Int => self.sink.mr(Gpr::from_preg(dst_p), Gpr::from_preg(src_p)),
                RegClass::Float => self.sink.fmr(Fpr::from_preg(dst_p), Fpr::from_preg(src_p)),
                RegClass::Vector => self.sink.vmr(Vr::from_preg(dst_p), Vr::from_preg(src_p)),
            },
            (Some(src_p), None) => {
                let slot = to
                    .as_stack()
                    .ok_or_else(|| InternalError("invalid regalloc2 spill dst".to_owned()))?;
                let off = self.layout.spill_offset(slot);
                match src_p.class() {
                    RegClass::Int => self.emit_std_off(Gpr::from_preg(src_p), Gpr::SP, off),
                    RegClass::Float => self.emit_stfd_off(Fpr::from_preg(src_p), Gpr::SP, off),
                    RegClass::Vector => self.emit_stvx_sp(Vr::from_preg(src_p), off),
                }
            }
            (None, Some(dst_p)) => {
                let slot = from
                    .as_stack()
                    .ok_or_else(|| InternalError("invalid regalloc2 reload src".to_owned()))?;
                let off = self.layout.spill_offset(slot);
                match dst_p.class() {
                    RegClass::Int => self.emit_ld_off(Gpr::from_preg(dst_p), Gpr::SP, off),
                    RegClass::Float => self.emit_lfd_off(Fpr::from_preg(dst_p), Gpr::SP, off),
                    RegClass::Vector => self.emit_lvx_sp(Vr::from_preg(dst_p), off),
                }
            }
            (None, None) => {
                return Err(InternalError(
                    "ppc64 backend: unexpected stack-to-stack regalloc2 move".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn emit_jump_to(&mut self, target: Block, next_block: Option<Block>) {
        if next_block == Some(target) {
            return;
        }
        let offset = self.sink.len();
        self.sink.b(0);
        self.branch_fixups.push(BranchFixup {
            offset,
            target,
            cond: None,
        });
    }

    fn emit_cond_branch(
        &mut self,
        cond: BranchCond,
        likely: Option<bool>,
        then_target: Block,
        else_target: Block,
        next_block: Option<Block>,
    ) {
        if next_block == Some(else_target) {
            self.emit_single_cond_branch(cond, likely, then_target);
        } else if next_block == Some(then_target) {
            let inv_likely = likely.map(|b| !b);
            self.emit_single_cond_branch(cond.invert(), inv_likely, else_target);
        } else {
            self.emit_single_cond_branch(cond, likely, then_target);
            self.emit_jump_to(else_target, next_block);
        }
    }

    fn emit_single_cond_branch(&mut self, cond: BranchCond, likely: Option<bool>, target: Block) {
        if self.use_long_cond_branches {
            let inv_likely = likely.map(|b| !b);
            self.sink.bc(cond.invert(), inv_likely, 8);
            let offset = self.sink.len();
            self.sink.b(0);
            self.branch_fixups.push(BranchFixup {
                offset,
                target,
                cond: None,
            });
        } else {
            let offset = self.sink.len();
            self.sink.bc(cond, likely, 0);
            self.branch_fixups.push(BranchFixup {
                offset,
                target,
                cond: Some((cond, likely)),
            });
        }
    }

    fn emit_all(mut self) -> Result<Option<CompiledPpc64Code>> {
        self.emit_prologue();

        let num_blocks = self.vcode.blocks.len();
        for b_idx in 0..num_blocks {
            let blk = Block::new(b_idx);
            let next_blk = (b_idx + 1 < num_blocks).then(|| Block::new(b_idx + 1));
            self.block_offsets[b_idx] = self.sink.len();

            // Collect block items and run Cell PPE straight-line scheduling on barrier-free runs.
            let items: Vec<InstOrEdit<'_>> =
                self.output.block_insts_and_edits(self.vcode, blk).collect();
            let mut idx = 0usize;
            while idx < items.len() {
                match items[idx] {
                    InstOrEdit::Edit(edit) => {
                        self.emit_edit(edit)?;
                        idx += 1;
                    }
                    InstOrEdit::Inst(first_inst) => {
                        if self.vcode.insts[first_inst.index()].is_scheduling_barrier() {
                            self.emit_inst(first_inst, next_blk)?;
                            idx += 1;
                        } else {
                            let mut run = vec![first_inst];
                            idx += 1;
                            while idx < items.len() {
                                if let InstOrEdit::Inst(next_i) = items[idx]
                                    && !self.vcode.insts[next_i.index()].is_scheduling_barrier()
                                {
                                    run.push(next_i);
                                    idx += 1;
                                } else {
                                    break;
                                }
                            }
                            schedule_straight_line_run(self.vcode, self.output, &mut run);
                            for inst in run {
                                self.emit_inst(inst, next_blk)?;
                            }
                        }
                    }
                }
            }
        }

        let code_len = self.sink.len();

        // Emit jump tables (4-byte aligned `i32` deltas relative to table base).
        let mut jt_offsets = Vec::with_capacity(self.jump_tables.len());
        let jump_tables = std::mem::take(&mut self.jump_tables);
        for jt in &jump_tables {
            self.sink.align_with_nops(4);
            let tbl_off = self.sink.len();
            jt_offsets.push(tbl_off);
            for &target_blk in &jt.targets {
                let target_off = self.block_offsets[target_blk.index()];
                let delta = i32::try_from(target_off as isize - tbl_off as isize)
                    .map_err(|_| InternalError("ppc64 jump table delta overflow".to_owned()))?;
                self.sink.emit_raw_bytes(&delta.to_be_bytes());
            }
        }

        // Emit 4-byte aligned scalar `f32` constant pool (raw bits for `lfs`, preserving sNaN).
        let mut c4_offsets = Vec::with_capacity(self.const4_pool.len());
        let c4_pool = std::mem::take(&mut self.const4_pool);
        if !c4_pool.is_empty() {
            self.sink.align_with_nops(4);
            for bits in c4_pool {
                c4_offsets.push(self.sink.len());
                self.sink.emit_raw_bytes(&bits.to_be_bytes());
            }
        }

        // Emit 8-byte aligned scalar `f64` constant pool.
        let mut c8_offsets = Vec::with_capacity(self.const8_pool.len());
        let c8_pool = std::mem::take(&mut self.const8_pool);
        if !c8_pool.is_empty() {
            self.sink.align_with_nops(8);
            for bits in c8_pool {
                c8_offsets.push(self.sink.len());
                self.sink.emit_raw_bytes(&bits.to_be_bytes());
            }
        }

        // Emit 16-byte aligned 128-bit VMX vector constant pool.
        let mut c16_offsets = Vec::with_capacity(self.const16_pool.len());
        let c16_pool = std::mem::take(&mut self.const16_pool);
        if !c16_pool.is_empty() {
            self.sink.align_with_nops(16);
            for bytes in c16_pool {
                c16_offsets.push(self.sink.len());
                self.sink.emit_raw_bytes(&bytes);
            }
        }

        // Patch all branch fixups.
        for fix in &self.branch_fixups {
            let target_off = self.block_offsets[fix.target.index()];
            let rel = i32::try_from(target_off as isize - fix.offset as isize)
                .map_err(|_| InternalError("ppc64 branch displacement overflow".to_owned()))?;
            match fix.cond {
                None => {
                    if !(-33_554_432..=33_554_428).contains(&rel) || (rel & 3) != 0 {
                        return Err(InternalError(format!(
                            "ppc64 unconditional branch displacement {rel} out of 26-bit range"
                        )));
                    }
                    self.sink
                        .patch_u32(fix.offset, CodeSink::encode_b(rel, false));
                }
                Some((cond, likely)) => {
                    let Ok(rel16) = i16::try_from(rel) else {
                        // Signal caller to retry cleanly with long conditional branches (`bc !c, +8; b`).
                        return Ok(None);
                    };
                    self.sink
                        .patch_u32(fix.offset, CodeSink::encode_bc(cond, likely, rel16));
                }
            }
        }

        // Patch all PC-relative constant-pool & jump-table `addis r11, r11, hi; addi r11, r11, lo`.
        for fix in &self.pool_fixups {
            let target_off = match fix.target {
                PoolTarget::Const4(i) => c4_offsets[i],
                PoolTarget::Const8(i) => c8_offsets[i],
                PoolTarget::Const16(i) => c16_offsets[i],
                PoolTarget::JumpTable(i) => jt_offsets[i],
            };
            let delta = i32::try_from(target_off as isize - fix.pc_base as isize)
                .map_err(|_| InternalError("ppc64 pool delta overflow".to_owned()))?;
            let lo = delta as i16;
            let hi32 = delta
                .checked_sub(i32::from(lo))
                .ok_or_else(|| InternalError("ppc64 pool delta hi/lo overflow".to_owned()))?;
            let hi = (hi32 >> 16) as i16;
            let mut tmp = CodeSink::with_capacity(8);
            tmp.addis(Gpr::R11, Gpr::R11, hi);
            tmp.addi(Gpr::R11, Gpr::R11, lo);
            let w0 = u32::from_be_bytes([
                tmp.as_bytes()[0],
                tmp.as_bytes()[1],
                tmp.as_bytes()[2],
                tmp.as_bytes()[3],
            ]);
            let w1 = u32::from_be_bytes([
                tmp.as_bytes()[4],
                tmp.as_bytes()[5],
                tmp.as_bytes()[6],
                tmp.as_bytes()[7],
            ]);
            self.sink.patch_u32(fix.patch_at, w0);
            self.sink.patch_u32(fix.patch_at + 4, w1);
        }

        let code = self.sink.into_bytes();
        let ppe_stats = analyze_ppe_machine_code(&code, code_len, self.output.num_spillslots);

        Ok(Some(CompiledPpc64Code {
            code,
            code_len,
            alignment: 16,
            relocs: self.relocs,
            abi: self.layout.abi,
            ppe_stats,
        }))
    }

    fn require_gpr(allocs: &[Allocation], idx: usize) -> Result<Gpr> {
        allocs
            .get(idx)
            .copied()
            .and_then(alloc_gpr)
            .ok_or_else(|| InternalError(format!("ppc64 emitter: missing GPR at operand {idx}")))
    }

    fn require_fpr(allocs: &[Allocation], idx: usize) -> Result<Fpr> {
        allocs
            .get(idx)
            .copied()
            .and_then(alloc_fpr)
            .ok_or_else(|| InternalError(format!("ppc64 emitter: missing FPR at operand {idx}")))
    }

    fn require_vr(allocs: &[Allocation], idx: usize) -> Result<Vr> {
        allocs
            .get(idx)
            .copied()
            .and_then(alloc_vr)
            .ok_or_else(|| InternalError(format!("ppc64 emitter: missing VR at operand {idx}")))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "emits machine code for every Ppc64Inst variant"
    )]
    fn emit_inst(&mut self, inst: Inst, next_block: Option<Block>) -> Result<()> {
        let allocs = self.output.inst_allocs(inst);
        let op = self.vcode.insts[inst.index()].clone();

        match op {
            Ppc64Inst::IncomingRegArg { .. } => {}

            Ppc64Inst::IncomingStackArg {
                caller_offset,
                is_float,
                is_f32,
            } => {
                let off = self.layout.frame_size + self.layout.incoming_stack_base + caller_offset;
                if is_float {
                    let dst = Self::require_fpr(allocs, 0)?;
                    if is_f32 {
                        // Big-endian 8-byte parameter slot holds f32 in low 4 bytes (+4).
                        self.emit_add_offset(Gpr::R11, Gpr::SP, off + 4);
                        self.sink.lfs(dst, 0, Gpr::R11);
                    } else {
                        self.emit_lfd_off(dst, Gpr::SP, off);
                    }
                } else {
                    let dst = Self::require_gpr(allocs, 0)?;
                    self.emit_ld_off(dst, Gpr::SP, off);
                }
            }

            Ppc64Inst::IntConst { val } => {
                let dst = Self::require_gpr(allocs, 0)?;
                self.sink.load_imm64(dst, val);
            }

            Ppc64Inst::FloatConst { bits, is_f32 } => {
                let dst = Self::require_fpr(allocs, 0)?;
                if is_f32 {
                    let idx = self.intern_const4(bits as u32);
                    self.emit_pool_addr_in_r11(PoolTarget::Const4(idx));
                    self.sink.lfs(dst, 0, Gpr::R11);
                } else {
                    let idx = self.intern_const8(bits);
                    self.emit_pool_addr_in_r11(PoolTarget::Const8(idx));
                    self.sink.lfd(dst, 0, Gpr::R11);
                }
            }

            Ppc64Inst::VecConst { bytes } => {
                let dst = Self::require_vr(allocs, 0)?;
                let idx = self.intern_const16(bytes);
                self.emit_pool_addr_in_r11(PoolTarget::Const16(idx));
                self.sink.lvx(dst, Gpr::R0, Gpr::R11);
            }

            Ppc64Inst::StackAddr { slot_index, offset } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let base_off = self
                    .layout
                    .slot_offsets
                    .get(slot_index as usize)
                    .copied()
                    .ok_or_else(|| InternalError("missing stack slot offset".to_owned()))?;
                self.emit_add_offset(dst, Gpr::SP, base_off + offset);
            }

            Ppc64Inst::StackLoad {
                slot_index,
                offset,
                kind,
            } => {
                let base_off = self
                    .layout
                    .slot_offsets
                    .get(slot_index as usize)
                    .copied()
                    .ok_or_else(|| InternalError("missing stack slot offset".to_owned()))?;
                self.emit_load(kind, Gpr::SP, base_off + offset, allocs)?;
            }

            Ppc64Inst::StackStore {
                slot_index,
                offset,
                kind,
            } => {
                let base_off = self
                    .layout
                    .slot_offsets
                    .get(slot_index as usize)
                    .copied()
                    .ok_or_else(|| InternalError("missing stack slot offset".to_owned()))?;
                self.emit_store(kind, Gpr::SP, base_off + offset, allocs)?;
            }

            Ppc64Inst::Copy { class } => match class {
                RegClass::Int => {
                    self.sink
                        .mr(Self::require_gpr(allocs, 0)?, Self::require_gpr(allocs, 1)?);
                }
                RegClass::Float => {
                    self.sink
                        .fmr(Self::require_fpr(allocs, 0)?, Self::require_fpr(allocs, 1)?);
                }
                RegClass::Vector => {
                    self.sink
                        .vmr(Self::require_vr(allocs, 0)?, Self::require_vr(allocs, 1)?);
                }
            },

            Ppc64Inst::AluBin { op } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let lhs = Self::require_gpr(allocs, 1)?;
                let rhs = Self::require_gpr(allocs, 2)?;
                self.emit_alu_bin(op, dst, lhs, rhs);
            }

            Ppc64Inst::AluImm { op, imm } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let src = Self::require_gpr(allocs, 1)?;
                self.emit_alu_imm(op, dst, src, imm);
            }

            Ppc64Inst::AluUn { op } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let src = Self::require_gpr(allocs, 1)?;
                self.emit_alu_un(op, dst, src);
            }

            Ppc64Inst::IntCmp { kind, is_64 } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let lhs = Self::require_gpr(allocs, 1)?;
                let rhs = Self::require_gpr(allocs, 2)?;
                self.emit_int_cmp(kind, is_64, lhs, rhs);
                self.emit_cr_to_bool(dst, kind.branch_cond());
            }

            Ppc64Inst::IntCmpImm { kind, is_64, imm } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let lhs = Self::require_gpr(allocs, 1)?;
                if kind.is_unsigned() {
                    if let Ok(ui) = u16::try_from(imm) {
                        if is_64 {
                            self.sink.cmpldi(lhs, ui);
                        } else {
                            self.sink.cmplwi(lhs, ui);
                        }
                    } else {
                        self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                        if is_64 {
                            self.sink.cmpld(lhs, Gpr::R0);
                        } else {
                            self.sink.cmplw(lhs, Gpr::R0);
                        }
                    }
                } else if let Ok(si) = i16::try_from(imm) {
                    if is_64 {
                        self.sink.cmpdi(lhs, si);
                    } else {
                        self.sink.cmpwi(lhs, si);
                    }
                } else {
                    self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                    if is_64 {
                        self.sink.cmpd(lhs, Gpr::R0);
                    } else {
                        self.sink.cmpw(lhs, Gpr::R0);
                    }
                }
                self.emit_cr_to_bool(dst, kind.branch_cond());
            }

            Ppc64Inst::FloatCmp { kind } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let lhs = Self::require_fpr(allocs, 1)?;
                let rhs = Self::require_fpr(allocs, 2)?;
                self.emit_float_cmp(kind, dst, lhs, rhs);
            }

            Ppc64Inst::Select { class, cond_is_64 } => {
                let cond = Self::require_gpr(allocs, 1)?;
                match class {
                    RegClass::Int => {
                        let dst = Self::require_gpr(allocs, 0)?;
                        let a = Self::require_gpr(allocs, 2)?;
                        let b = Self::require_gpr(allocs, 3)?;
                        // Branchless ISA 2.02 select (zero mispredicts on Cell PPE):
                        // Zero-extend `I32` condition so dirty upper 32 bits never affect `CA`.
                        if cond_is_64 {
                            self.sink.addic(Gpr::R11, cond, -1);
                        } else {
                            self.sink.rldicl(Gpr::R11, cond, 0, 32);
                            self.sink.addic(Gpr::R11, Gpr::R11, -1);
                        }
                        self.sink.subfe(Gpr::R11, Gpr::R11, Gpr::R11);
                        self.sink.xor(Gpr::R0, a, b);
                        self.sink.and(Gpr::R0, Gpr::R0, Gpr::R11);
                        self.sink.xor(dst, a, Gpr::R0);
                    }
                    RegClass::Float => {
                        let dst = Self::require_fpr(allocs, 0)?;
                        let a = Self::require_fpr(allocs, 2)?;
                        let b = Self::require_fpr(allocs, 3)?;
                        self.sink.fmr(dst, a);
                        if cond_is_64 {
                            self.sink.cmpdi(cond, 0);
                        } else {
                            self.sink.cmpwi(cond, 0);
                        }
                        self.sink.bc(BranchCond::NE, None, 8);
                        self.sink.fmr(dst, b);
                    }
                    RegClass::Vector => {
                        let dst = Self::require_vr(allocs, 0)?;
                        let a = Self::require_vr(allocs, 2)?;
                        let b = Self::require_vr(allocs, 3)?;
                        self.sink.vmr(dst, a);
                        if cond_is_64 {
                            self.sink.cmpdi(cond, 0);
                        } else {
                            self.sink.cmpwi(cond, 0);
                        }
                        self.sink.bc(BranchCond::NE, None, 8);
                        self.sink.vmr(dst, b);
                    }
                }
            }

            Ppc64Inst::Load { kind, offset } => {
                let base = Self::require_gpr(allocs, 1)?;
                self.emit_load(kind, base, offset, allocs)?;
            }

            Ppc64Inst::LoadIndexed { kind } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let base = Self::require_gpr(allocs, 1)?;
                let index = Self::require_gpr(allocs, 2)?;
                match kind {
                    LoadKind::U8 => self.sink.lbzx(dst, base, index),
                    LoadKind::S8 => {
                        self.sink.lbzx(dst, base, index);
                        self.sink.extsb(dst, dst);
                    }
                    LoadKind::U16 => self.sink.lhzx(dst, base, index),
                    LoadKind::S16 => self.sink.lhax(dst, base, index),
                    LoadKind::U32 => self.sink.lwzx(dst, base, index),
                    LoadKind::S32 => self.sink.lwax(dst, base, index),
                    LoadKind::I64 => self.sink.ldx(dst, base, index),
                    LoadKind::LeU16 => self.sink.lhbrx(dst, base, index),
                    LoadKind::LeS16 => {
                        self.sink.lhbrx(dst, base, index);
                        self.sink.extsh(dst, dst);
                    }
                    LoadKind::LeU32 => self.sink.lwbrx(dst, base, index),
                    LoadKind::LeS32 => {
                        self.sink.lwbrx(dst, base, index);
                        self.sink.extsw(dst, dst);
                    }
                    _ => {
                        self.sink.add(Gpr::R11, base, index);
                        self.emit_load(kind, Gpr::R11, 0, allocs)?;
                    }
                }
            }

            Ppc64Inst::Store { kind, offset } => {
                let base = Self::require_gpr(allocs, 1)?;
                self.emit_store(kind, base, offset, allocs)?;
            }

            Ppc64Inst::StoreIndexed { kind } => {
                let val = Self::require_gpr(allocs, 0)?;
                let base = Self::require_gpr(allocs, 1)?;
                let index = Self::require_gpr(allocs, 2)?;
                match kind {
                    StoreKind::I8 => self.sink.stbx(val, base, index),
                    StoreKind::I16 => self.sink.sthx(val, base, index),
                    StoreKind::I32 => self.sink.stwx(val, base, index),
                    StoreKind::I64 => self.sink.stdx(val, base, index),
                    StoreKind::Le16 => self.sink.sthbrx(val, base, index),
                    StoreKind::Le32 => self.sink.stwbrx(val, base, index),
                    _ => {
                        self.sink.add(Gpr::R11, base, index);
                        self.emit_store(kind, Gpr::R11, 0, allocs)?;
                    }
                }
            }

            Ppc64Inst::AtomicLoad { bytes, ordering } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let addr = Self::require_gpr(allocs, 1)?;
                if ordering == AtomicOrdering::SeqCst {
                    self.sink.sync();
                }
                match bytes {
                    1 => self.sink.lbz(dst, 0, addr),
                    2 => self.sink.lhz(dst, 0, addr),
                    4 => self.sink.lwz(dst, 0, addr),
                    _ => self.sink.ld(dst, 0, addr),
                }
                // PowerPC load-acquire sequence: data-dependent branch + `isync`.
                self.sink.cmpd(dst, dst);
                self.sink.bc(BranchCond::NE, Some(false), 4);
                self.sink.isync();
            }

            Ppc64Inst::AtomicStore { bytes } => {
                let val = Self::require_gpr(allocs, 0)?;
                let addr = Self::require_gpr(allocs, 1)?;
                self.sink.sync();
                match bytes {
                    1 => self.sink.stb(val, 0, addr),
                    2 => self.sink.sth(val, 0, addr),
                    4 => self.sink.stw(val, 0, addr),
                    _ => self.sink.std(val, 0, addr),
                }
            }

            Ppc64Inst::AtomicCas { is_64 } => {
                let prev = Self::require_gpr(allocs, 0)?;
                let addr = Self::require_gpr(allocs, 1)?;
                let expected = Self::require_gpr(allocs, 2)?;
                let new_val = Self::require_gpr(allocs, 3)?;
                self.sink.sync();
                let loop_start = self.sink.len();
                if is_64 {
                    self.sink.ldarx(prev, Gpr::R0, addr);
                    self.sink.cmpd(prev, expected);
                } else {
                    self.sink.lwarx(prev, Gpr::R0, addr);
                    self.sink.cmpw(prev, expected);
                }
                // If `prev != expected`, jump past `stwcx./stdcx.` + retry branch (+12 bytes).
                self.sink.bc(BranchCond::NE, Some(false), 12);
                if is_64 {
                    self.sink.stdcx_dot(new_val, Gpr::R0, addr);
                } else {
                    self.sink.stwcx_dot(new_val, Gpr::R0, addr);
                }
                let back_rel = (loop_start as i32 - self.sink.len() as i32) as i16;
                self.sink.bc(BranchCond::NE, Some(false), back_rel);
                self.sink.isync();
            }

            Ppc64Inst::AtomicRmw {
                kind,
                is_64,
                ordering,
            } => {
                let prev = Self::require_gpr(allocs, 0)?;
                let addr = Self::require_gpr(allocs, 1)?;
                let operand = Self::require_gpr(allocs, 2)?;
                if ordering == AtomicOrdering::Release {
                    self.sink.lwsync();
                } else {
                    self.sink.sync();
                }
                let loop_start = self.sink.len();
                if is_64 {
                    self.sink.ldarx(prev, Gpr::R0, addr);
                } else {
                    self.sink.lwarx(prev, Gpr::R0, addr);
                }
                let store_reg = match kind {
                    AtomicRmwKind::Xchg => operand,
                    AtomicRmwKind::Add => {
                        self.sink.add(Gpr::R11, prev, operand);
                        Gpr::R11
                    }
                    AtomicRmwKind::Sub => {
                        self.sink.subf(Gpr::R11, operand, prev);
                        Gpr::R11
                    }
                    AtomicRmwKind::And => {
                        self.sink.and(Gpr::R11, prev, operand);
                        Gpr::R11
                    }
                    AtomicRmwKind::Or => {
                        self.sink.or(Gpr::R11, prev, operand);
                        Gpr::R11
                    }
                    AtomicRmwKind::Xor => {
                        self.sink.xor(Gpr::R11, prev, operand);
                        Gpr::R11
                    }
                };
                if is_64 {
                    self.sink.stdcx_dot(store_reg, Gpr::R0, addr);
                } else {
                    self.sink.stwcx_dot(store_reg, Gpr::R0, addr);
                }
                let back_rel = (loop_start as i32 - self.sink.len() as i32) as i16;
                self.sink.bc(BranchCond::NE, Some(false), back_rel);
                if ordering != AtomicOrdering::Release {
                    self.sink.isync();
                }
            }

            Ppc64Inst::Fence => {
                self.sink.sync();
            }

            Ppc64Inst::FpBin { op } => {
                let dst = Self::require_fpr(allocs, 0)?;
                let lhs = Self::require_fpr(allocs, 1)?;
                let rhs = Self::require_fpr(allocs, 2)?;
                self.emit_fp_bin(op, dst, lhs, rhs);
            }

            Ppc64Inst::FpFma { is_f32 } => {
                let dst = Self::require_fpr(allocs, 0)?;
                let a = Self::require_fpr(allocs, 1)?;
                let b = Self::require_fpr(allocs, 2)?;
                let c = Self::require_fpr(allocs, 3)?;
                if is_f32 {
                    self.sink.fmadds(dst, a, b, c);
                } else {
                    self.sink.fmadd(dst, a, b, c);
                }
            }

            Ppc64Inst::FpUn { op } => {
                let dst = Self::require_fpr(allocs, 0)?;
                let src = Self::require_fpr(allocs, 1)?;
                match op {
                    FpUnOp::Neg => self.sink.fneg(dst, src),
                    FpUnOp::Abs => self.sink.fabs(dst, src),
                    FpUnOp::Sqrt32 => self.sink.fsqrts(dst, src),
                    FpUnOp::Sqrt64 => self.sink.fsqrt(dst, src),
                    FpUnOp::Promote32To64 => self.sink.fmr(dst, src),
                    FpUnOp::Demote64To32 => self.sink.frsp(dst, src),
                }
            }

            Ppc64Inst::IntToFloat {
                src_is_64,
                src_signed,
                dst_is_f32,
            } => {
                let dst = Self::require_fpr(allocs, 0)?;
                let src = Self::require_gpr(allocs, 1)?;
                let sc = self.layout.fp_scratch_off;
                debug_assert!(sc > 0, "IntToFloat requires allocated fp_scratch_off");
                if src_signed && src_is_64 && dst_is_f32 {
                    // Single-rounding IEEE-754 `i64 -> f32` (JVMS `l2f`) on Power ISA 2.02:
                    // For `-2^53 <= src < 2^53`, `fcfid` is exact so `frsp` performs the only
                    // rounding. Otherwise fold the low 11 sticky bits into bit 0 of `src >> 11`
                    // (fits exactly in 53-bit `f64`), scale by exact `2^11 = 2048.0`, then `frsp`.
                    self.sink.sradi(Gpr::R11, src, 53);
                    self.sink.addi(Gpr::R12, Gpr::R11, 1);
                    self.sink.cmpldi(Gpr::R12, 1);
                    let br_large = self.sink.len();
                    self.sink.bc(BranchCond::GT, Some(false), 0);
                    self.emit_std_off(src, Gpr::SP, sc);
                    self.emit_lfd_off(dst, Gpr::SP, sc);
                    self.sink.fcfid(dst, dst);
                    self.sink.frsp(dst, dst);
                    let br_done = self.sink.len();
                    self.sink.b(0);
                    let large_off = self.sink.len();
                    self.sink.patch_u32(
                        br_large,
                        CodeSink::encode_bc(
                            BranchCond::GT,
                            Some(false),
                            (large_off - br_large) as i16,
                        ),
                    );
                    self.sink.sradi(Gpr::R0, src, 11);
                    self.sink.andi_dot(Gpr::R11, src, 0x7FF);
                    self.sink.addi(Gpr::R11, Gpr::R11, 0x7FF);
                    self.sink.srwi(Gpr::R11, Gpr::R11, 11);
                    self.sink.or(Gpr::R0, Gpr::R0, Gpr::R11);
                    self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                    self.emit_lfd_off(dst, Gpr::SP, sc);
                    self.sink.fcfid(dst, dst);
                    // Scale exact `f64` by `2048.0` (`0x40A0_0000_0000_0000`, exponent +11 only).
                    self.sink.lis(Gpr::R0, 0x40A0);
                    self.sink.sldi(Gpr::R0, Gpr::R0, 32);
                    self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                    self.emit_lfd_off(Fpr::F0, Gpr::SP, sc);
                    self.sink.fmul(dst, dst, Fpr::F0);
                    self.sink.frsp(dst, dst);
                    let done_off = self.sink.len();
                    self.sink.patch_u32(
                        br_done,
                        CodeSink::encode_b((done_off - br_done) as i32, false),
                    );
                } else if !src_signed && src_is_64 && dst_is_f32 {
                    // Single-rounding IEEE-754 `u64 -> f32` on Power ISA 2.02:
                    // If `src < 2^53`, `fcfid` is exact; else fold low 12 sticky bits into bit 0
                    // of `src >> 12` (non-negative `< 2^52`), `fcfid`, scale by `4096.0`, `frsp`.
                    self.sink.srdi(Gpr::R0, src, 53);
                    self.sink.cmpdi(Gpr::R0, 0);
                    let br_large = self.sink.len();
                    self.sink.bc(BranchCond::NE, Some(false), 0);
                    self.emit_std_off(src, Gpr::SP, sc);
                    self.emit_lfd_off(dst, Gpr::SP, sc);
                    self.sink.fcfid(dst, dst);
                    self.sink.frsp(dst, dst);
                    let br_done = self.sink.len();
                    self.sink.b(0);
                    let large_off = self.sink.len();
                    self.sink.patch_u32(
                        br_large,
                        CodeSink::encode_bc(
                            BranchCond::NE,
                            Some(false),
                            (large_off - br_large) as i16,
                        ),
                    );
                    self.sink.srdi(Gpr::R0, src, 12);
                    self.sink.andi_dot(Gpr::R11, src, 0xFFF);
                    self.sink.addi(Gpr::R11, Gpr::R11, 0xFFF);
                    self.sink.srwi(Gpr::R11, Gpr::R11, 12);
                    self.sink.or(Gpr::R0, Gpr::R0, Gpr::R11);
                    self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                    self.emit_lfd_off(dst, Gpr::SP, sc);
                    self.sink.fcfid(dst, dst);
                    // Scale exact `f64` by `4096.0` (`0x40B0_0000_0000_0000`, exponent +12 only).
                    self.sink.lis(Gpr::R0, 0x40B0);
                    self.sink.sldi(Gpr::R0, Gpr::R0, 32);
                    self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                    self.emit_lfd_off(Fpr::F0, Gpr::SP, sc);
                    self.sink.fmul(dst, dst, Fpr::F0);
                    self.sink.frsp(dst, dst);
                    let done_off = self.sink.len();
                    self.sink.patch_u32(
                        br_done,
                        CodeSink::encode_b((done_off - br_done) as i32, false),
                    );
                } else {
                    if src_signed {
                        let val_reg = if src_is_64 {
                            src
                        } else {
                            self.sink.extsw(Gpr::R0, src);
                            Gpr::R0
                        };
                        self.emit_std_off(val_reg, Gpr::SP, sc);
                        self.emit_lfd_off(dst, Gpr::SP, sc);
                        self.sink.fcfid(dst, dst);
                    } else if !src_is_64 {
                        self.sink.rldicl(Gpr::R0, src, 0, 32);
                        self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                        self.emit_lfd_off(dst, Gpr::SP, sc);
                        self.sink.fcfid(dst, dst);
                    } else {
                        // Exact IEEE u64 -> f64 using Power ISA 2.02 `fcfid`:
                        // If bit 63 is 0 -> direct `fcfid`; else convert `(x >> 1) | (x & 1)` and double.
                        self.sink.cmpdi(src, 0);
                        let br_neg = self.sink.len();
                        self.sink.bc(BranchCond::LT, Some(false), 0);
                        self.emit_std_off(src, Gpr::SP, sc);
                        self.emit_lfd_off(dst, Gpr::SP, sc);
                        self.sink.fcfid(dst, dst);
                        let br_done = self.sink.len();
                        self.sink.b(0);
                        let neg_off = self.sink.len();
                        self.sink.patch_u32(
                            br_neg,
                            CodeSink::encode_bc(
                                BranchCond::LT,
                                Some(false),
                                (neg_off - br_neg) as i16,
                            ),
                        );
                        self.sink.srdi(Gpr::R0, src, 1);
                        self.sink.andi_dot(Gpr::R11, src, 1);
                        self.sink.or(Gpr::R0, Gpr::R0, Gpr::R11);
                        self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                        self.emit_lfd_off(dst, Gpr::SP, sc);
                        self.sink.fcfid(dst, dst);
                        self.sink.fadd(dst, dst, dst);
                        let done_off = self.sink.len();
                        self.sink.patch_u32(
                            br_done,
                            CodeSink::encode_b((done_off - br_done) as i32, false),
                        );
                    }
                    if dst_is_f32 {
                        self.sink.frsp(dst, dst);
                    }
                }
            }

            Ppc64Inst::FloatToIntSat {
                dst_is_64,
                dst_signed,
            } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let src = Self::require_fpr(allocs, 1)?;
                let sc = self.layout.fp_scratch_off;
                debug_assert!(sc > 0, "FloatToIntSat requires allocated fp_scratch_off");
                // Java / CLIF saturating NaN -> 0 check (`fcmpu` sets CR0.SO iff unordered/NaN).
                self.sink.li(dst, 0);
                self.sink.fcmpu(src, src);
                let br_nan = self.sink.len();
                self.sink.bc(BranchCond::SO, Some(false), 0);
                if dst_signed {
                    if dst_is_64 {
                        self.sink.fctidz(Fpr::F0, src);
                        self.emit_stfd_off(Fpr::F0, Gpr::SP, sc);
                        self.emit_ld_off(dst, Gpr::SP, sc);
                    } else {
                        self.sink.fctiwz(Fpr::F0, src);
                        self.emit_stfd_off(Fpr::F0, Gpr::SP, sc);
                        // Big-endian: low 32-bit word of 64-bit FPR doubleword is at `sc + 4`!
                        self.emit_add_offset(Gpr::R11, Gpr::SP, sc + 4);
                        self.sink.lwa(dst, 0, Gpr::R11);
                    }
                } else if !dst_is_64 {
                    // Unsigned 32-bit saturating conversion via `fctidz`:
                    // negative -> 0; >= 2^32 (including +Inf) -> u32::MAX (0xFFFF_FFFF).
                    self.sink.fctidz(Fpr::F0, src);
                    self.emit_stfd_off(Fpr::F0, Gpr::SP, sc);
                    self.emit_ld_off(dst, Gpr::SP, sc);
                    self.sink.cmpdi(dst, 0);
                    self.sink.bc(BranchCond::GE, None, 8);
                    self.sink.li(dst, 0);
                    self.sink.srdi(Gpr::R0, dst, 32);
                    self.sink.cmpdi(Gpr::R0, 0);
                    self.sink.bc(BranchCond::EQ, None, 12);
                    self.sink.li(dst, -1);
                    self.sink.rldicl(dst, dst, 0, 32);
                } else {
                    // Unsigned 64-bit saturating conversion on Power ISA 2.02 (no `fctiduz`):
                    // Compare against 2^63 (`0x43E0_0000_0000_0000`). If `< 2^63`, use `fctidz`
                    // and clamp negative to 0. If `>= 2^63`, subtract 2^63, run `fctidz` (which
                    // saturates `>= 2^64` / `+Inf` to `i64::MAX`), and set bit 63.
                    self.sink.lis(Gpr::R0, 0x43E0);
                    self.sink.sldi(Gpr::R0, Gpr::R0, 32);
                    self.emit_std_off(Gpr::R0, Gpr::SP, sc);
                    self.emit_lfd_off(Fpr::F0, Gpr::SP, sc);
                    self.sink.fcmpu(src, Fpr::F0);
                    let br_ge_2p63 = self.sink.len();
                    self.sink.bc(BranchCond::GE, Some(false), 0);
                    // `src < 2^63`:
                    self.sink.fctidz(Fpr::F0, src);
                    self.emit_stfd_off(Fpr::F0, Gpr::SP, sc);
                    self.emit_ld_off(dst, Gpr::SP, sc);
                    self.sink.cmpdi(dst, 0);
                    self.sink.bc(BranchCond::GE, None, 8);
                    self.sink.li(dst, 0);
                    let br_done = self.sink.len();
                    self.sink.b(0);
                    // `src >= 2^63`:
                    let ge_off = self.sink.len();
                    self.sink.patch_u32(
                        br_ge_2p63,
                        CodeSink::encode_bc(
                            BranchCond::GE,
                            Some(false),
                            (ge_off - br_ge_2p63) as i16,
                        ),
                    );
                    self.sink.fsub(Fpr::F0, src, Fpr::F0);
                    self.sink.fctidz(Fpr::F0, Fpr::F0);
                    self.emit_stfd_off(Fpr::F0, Gpr::SP, sc);
                    self.emit_ld_off(dst, Gpr::SP, sc);
                    self.sink.lis(Gpr::R0, -32768);
                    self.sink.sldi(Gpr::R0, Gpr::R0, 32);
                    self.sink.or(dst, dst, Gpr::R0);
                    let after_u64 = self.sink.len();
                    self.sink.patch_u32(
                        br_done,
                        CodeSink::encode_b((after_u64 - br_done) as i32, false),
                    );
                }
                let done_off = self.sink.len();
                self.sink.patch_u32(
                    br_nan,
                    CodeSink::encode_bc(BranchCond::SO, Some(false), (done_off - br_nan) as i16),
                );
            }

            Ppc64Inst::BitcastIntFloat {
                int_to_float,
                is_64,
            } => {
                let sc = self.layout.fp_scratch_off;
                debug_assert!(sc > 0, "BitcastIntFloat requires allocated fp_scratch_off");
                if int_to_float {
                    let dst = Self::require_fpr(allocs, 0)?;
                    let src = Self::require_gpr(allocs, 1)?;
                    if is_64 {
                        self.emit_std_off(src, Gpr::SP, sc);
                        self.emit_lfd_off(dst, Gpr::SP, sc);
                    } else {
                        self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                        self.sink.stw(src, 0, Gpr::R11);
                        self.sink.lfs(dst, 0, Gpr::R11);
                    }
                } else {
                    let dst = Self::require_gpr(allocs, 0)?;
                    let src = Self::require_fpr(allocs, 1)?;
                    if is_64 {
                        self.emit_stfd_off(src, Gpr::SP, sc);
                        self.emit_ld_off(dst, Gpr::SP, sc);
                    } else {
                        self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                        self.sink.stfs(src, 0, Gpr::R11);
                        self.sink.lwz(dst, 0, Gpr::R11);
                    }
                }
            }

            Ppc64Inst::VecSplat { lane } => {
                let dst = Self::require_vr(allocs, 0)?;
                let sc = self.layout.vec_scratch_off;
                debug_assert!(sc > 0, "VecSplat requires allocated vec_scratch_off");
                self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                match lane {
                    VecLane::I8x16 => {
                        let src = Self::require_gpr(allocs, 1)?;
                        self.sink.stb(src, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vspltb(dst, Vr::V1, 0);
                    }
                    VecLane::I16x8 => {
                        let src = Self::require_gpr(allocs, 1)?;
                        self.sink.sth(src, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vsplth(dst, Vr::V1, 0);
                    }
                    VecLane::I32x4 => {
                        let src = Self::require_gpr(allocs, 1)?;
                        self.sink.stw(src, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vspltw(dst, Vr::V1, 0);
                    }
                    VecLane::F32x4 => {
                        let src = Self::require_fpr(allocs, 1)?;
                        self.sink.stfs(src, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vspltw(dst, Vr::V1, 0);
                    }
                    VecLane::I64x2 => {
                        let src = Self::require_gpr(allocs, 1)?;
                        self.sink.std(src, 0, Gpr::R11);
                        self.sink.std(src, 8, Gpr::R11);
                        self.sink.lvx(dst, Gpr::R0, Gpr::R11);
                    }
                    VecLane::F64x2 => {
                        let src = Self::require_fpr(allocs, 1)?;
                        self.sink.stfd(src, 0, Gpr::R11);
                        self.sink.stfd(src, 8, Gpr::R11);
                        self.sink.lvx(dst, Gpr::R0, Gpr::R11);
                    }
                }
            }

            Ppc64Inst::VecExtractLane { lane, idx } => {
                let vec = Self::require_vr(allocs, 1)?;
                let sc = self.layout.vec_scratch_off;
                debug_assert!(sc > 0, "VecExtractLane requires allocated vec_scratch_off");
                self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                self.sink.stvx(vec, Gpr::R0, Gpr::R11);
                match lane {
                    VecLane::I8x16 => {
                        self.sink
                            .lbz(Self::require_gpr(allocs, 0)?, i16::from(idx & 15), Gpr::R11);
                    }
                    VecLane::I16x8 => {
                        self.sink.lhz(
                            Self::require_gpr(allocs, 0)?,
                            i16::from((idx & 7) * 2),
                            Gpr::R11,
                        );
                    }
                    VecLane::I32x4 => {
                        self.sink.lwz(
                            Self::require_gpr(allocs, 0)?,
                            i16::from((idx & 3) * 4),
                            Gpr::R11,
                        );
                    }
                    VecLane::I64x2 => {
                        self.sink.ld(
                            Self::require_gpr(allocs, 0)?,
                            i16::from((idx & 1) * 8),
                            Gpr::R11,
                        );
                    }
                    VecLane::F32x4 => {
                        self.sink.lfs(
                            Self::require_fpr(allocs, 0)?,
                            i16::from((idx & 3) * 4),
                            Gpr::R11,
                        );
                    }
                    VecLane::F64x2 => {
                        self.sink.lfd(
                            Self::require_fpr(allocs, 0)?,
                            i16::from((idx & 1) * 8),
                            Gpr::R11,
                        );
                    }
                }
            }

            Ppc64Inst::VecInsertLane { lane, idx } => {
                let dst = Self::require_vr(allocs, 0)?;
                let vec = Self::require_vr(allocs, 1)?;
                let sc = self.layout.vec_scratch_off;
                debug_assert!(sc > 0, "VecInsertLane requires allocated vec_scratch_off");
                self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                self.sink.stvx(vec, Gpr::R0, Gpr::R11);
                match lane {
                    VecLane::I8x16 => {
                        self.sink
                            .stb(Self::require_gpr(allocs, 2)?, i16::from(idx & 15), Gpr::R11);
                    }
                    VecLane::I16x8 => {
                        self.sink.sth(
                            Self::require_gpr(allocs, 2)?,
                            i16::from((idx & 7) * 2),
                            Gpr::R11,
                        );
                    }
                    VecLane::I32x4 => {
                        self.sink.stw(
                            Self::require_gpr(allocs, 2)?,
                            i16::from((idx & 3) * 4),
                            Gpr::R11,
                        );
                    }
                    VecLane::I64x2 => {
                        self.sink.std(
                            Self::require_gpr(allocs, 2)?,
                            i16::from((idx & 1) * 8),
                            Gpr::R11,
                        );
                    }
                    VecLane::F32x4 => {
                        self.sink.stfs(
                            Self::require_fpr(allocs, 2)?,
                            i16::from((idx & 3) * 4),
                            Gpr::R11,
                        );
                    }
                    VecLane::F64x2 => {
                        self.sink.stfd(
                            Self::require_fpr(allocs, 2)?,
                            i16::from((idx & 1) * 8),
                            Gpr::R11,
                        );
                    }
                }
                self.sink.lvx(dst, Gpr::R0, Gpr::R11);
            }

            Ppc64Inst::VecBin { op, lane } => {
                let dst = Self::require_vr(allocs, 0)?;
                let lhs = Self::require_vr(allocs, 1)?;
                let rhs = Self::require_vr(allocs, 2)?;
                self.emit_vec_bin(op, lane, dst, lhs, rhs)?;
            }

            Ppc64Inst::VecShift { op, lane } => {
                let dst = Self::require_vr(allocs, 0)?;
                let lhs = Self::require_vr(allocs, 1)?;
                let shift = Self::require_gpr(allocs, 2)?;
                let sc = self.layout.vec_scratch_off;
                debug_assert!(sc > 0, "VecShift requires allocated vec_scratch_off");
                self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                match lane {
                    VecLane::I8x16 => {
                        self.sink.stb(shift, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vspltb(Vr::V1, Vr::V1, 0);
                        match op {
                            VecShiftOp::Shl => self.sink.vslb(dst, lhs, Vr::V1),
                            VecShiftOp::Ushr => self.sink.vsrb(dst, lhs, Vr::V1),
                            VecShiftOp::Sshr => self.sink.vsrab(dst, lhs, Vr::V1),
                        }
                    }
                    VecLane::I16x8 => {
                        self.sink.sth(shift, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vsplth(Vr::V1, Vr::V1, 0);
                        match op {
                            VecShiftOp::Shl => self.sink.vslh(dst, lhs, Vr::V1),
                            VecShiftOp::Ushr => self.sink.vsrh(dst, lhs, Vr::V1),
                            VecShiftOp::Sshr => self.sink.vsrah(dst, lhs, Vr::V1),
                        }
                    }
                    VecLane::I32x4 => {
                        self.sink.stw(shift, 0, Gpr::R11);
                        self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R11);
                        self.sink.vspltw(Vr::V1, Vr::V1, 0);
                        match op {
                            VecShiftOp::Shl => self.sink.vslw(dst, lhs, Vr::V1),
                            VecShiftOp::Ushr => self.sink.vsrw(dst, lhs, Vr::V1),
                            VecShiftOp::Sshr => self.sink.vsraw(dst, lhs, Vr::V1),
                        }
                    }
                    VecLane::I64x2 => {
                        self.sink.stvx(lhs, Gpr::R0, Gpr::R11);
                        self.sink.andi_dot(Gpr::R12, shift, 63);
                        for lane_i in 0..2i16 {
                            let off = lane_i * 8;
                            self.sink.ld(Gpr::R0, off, Gpr::R11);
                            match op {
                                VecShiftOp::Shl => self.sink.sld(Gpr::R0, Gpr::R0, Gpr::R12),
                                VecShiftOp::Ushr => self.sink.srd(Gpr::R0, Gpr::R0, Gpr::R12),
                                VecShiftOp::Sshr => self.sink.srad(Gpr::R0, Gpr::R0, Gpr::R12),
                            }
                            self.sink.std(Gpr::R0, off, Gpr::R11);
                        }
                        self.sink.lvx(dst, Gpr::R0, Gpr::R11);
                    }
                    VecLane::F32x4 | VecLane::F64x2 => {
                        return Err(InternalError(format!(
                            "ppc64 emitter: unsupported VecShift {op:?} on float lane {lane:?}"
                        )));
                    }
                }
            }

            Ppc64Inst::VecFma { lane } => {
                let dst = Self::require_vr(allocs, 0)?;
                let a = Self::require_vr(allocs, 1)?;
                let b = Self::require_vr(allocs, 2)?;
                let c = Self::require_vr(allocs, 3)?;
                if lane == VecLane::F32x4 {
                    self.sink.vmaddfp(dst, a, b, c);
                } else {
                    // Scalarized `F64x2` fused multiply-add via `vec_scratch_off` + red-zone FPR save.
                    let sc = self.layout.vec_scratch_off;
                    debug_assert!(sc > 0, "F64x2 VecFma requires allocated vec_scratch_off");
                    self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                    self.sink.stvx(a, Gpr::R0, Gpr::R11);
                    self.sink.addi(Gpr::R12, Gpr::R11, 16);
                    self.sink.stvx(b, Gpr::R0, Gpr::R12);
                    self.sink.addi(Gpr::R12, Gpr::SP, -48);
                    self.sink.stvx(c, Gpr::R0, Gpr::R12);
                    self.sink.stfd(Fpr::F1, -16, Gpr::SP);
                    self.sink.stfd(Fpr(2), -24, Gpr::SP);
                    for lane_i in 0..2i16 {
                        let off = lane_i * 8;
                        self.sink.lfd(Fpr::F0, off, Gpr::R11);
                        self.sink.lfd(Fpr::F1, off + 16, Gpr::R11);
                        self.sink.lfd(Fpr(2), -48 + off, Gpr::SP);
                        self.sink.fmadd(Fpr::F0, Fpr::F0, Fpr::F1, Fpr(2));
                        self.sink.stfd(Fpr::F0, off, Gpr::R11);
                    }
                    self.sink.lfd(Fpr(2), -24, Gpr::SP);
                    self.sink.lfd(Fpr::F1, -16, Gpr::SP);
                    self.sink.lvx(dst, Gpr::R0, Gpr::R11);
                }
            }

            Ppc64Inst::VecUn { op, lane } => {
                let dst = Self::require_vr(allocs, 0)?;
                let src = Self::require_vr(allocs, 1)?;
                self.emit_vec_un(op, lane, dst, src)?;
            }

            Ppc64Inst::VecBitselect => {
                let dst = Self::require_vr(allocs, 0)?;
                let mask = Self::require_vr(allocs, 1)?;
                let if_one = Self::require_vr(allocs, 2)?;
                let if_zero = Self::require_vr(allocs, 3)?;
                // PowerPC `vsel(vt, va, vb, vc)`: bit=0 -> `va`, bit=1 -> `vb`.
                self.sink.vsel(dst, if_zero, if_one, mask);
            }

            Ppc64Inst::VecNarrow { lane, unsigned } => {
                let dst = Self::require_vr(allocs, 0)?;
                let lhs = Self::require_vr(allocs, 1)?;
                let rhs = Self::require_vr(allocs, 2)?;
                // Cranelift `unarrow` takes signed inputs and saturates to unsigned;
                // `snarrow` takes signed inputs and saturates to signed.
                match (lane, unsigned) {
                    (VecLane::I16x8, true) => self.sink.vpkshus(dst, lhs, rhs),
                    (VecLane::I32x4, true) => self.sink.vpkswus(dst, lhs, rhs),
                    (VecLane::I16x8, false) => self.sink.vpkshss(dst, lhs, rhs),
                    (VecLane::I32x4, false) => self.sink.vpkswss(dst, lhs, rhs),
                    _ => {
                        return Err(InternalError(format!(
                            "ppc64 emitter: unsupported VecNarrow lane {lane:?}"
                        )));
                    }
                }
            }

            Ppc64Inst::VecReduceBool { lane, all_true } => {
                let dst = Self::require_gpr(allocs, 0)?;
                let vec = Self::require_vr(allocs, 1)?;
                if all_true && matches!(lane, VecLane::I64x2 | VecLane::F64x2) {
                    // Each 64-bit lane is nonzero iff either of its 32-bit halves is nonzero.
                    let sc = self.layout.vec_scratch_off;
                    debug_assert!(
                        sc > 0,
                        "I64x2/F64x2 vall_true requires allocated vec_scratch_off"
                    );
                    self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                    self.sink.stvx(vec, Gpr::R0, Gpr::R11);
                    self.sink.ld(Gpr::R0, 0, Gpr::R11);
                    self.sink.ld(Gpr::R12, 8, Gpr::R11);
                    self.sink.li(dst, 0);
                    self.sink.cmpdi(Gpr::R0, 0);
                    self.sink.bc(BranchCond::EQ, None, 16);
                    self.sink.cmpdi(Gpr::R12, 0);
                    self.sink.bc(BranchCond::EQ, None, 8);
                    self.sink.li(dst, 1);
                } else {
                    self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                    match lane {
                        VecLane::I8x16 => self.sink.vcmpequb(Vr::V0, vec, Vr::V1, true),
                        VecLane::I16x8 => self.sink.vcmpequh(Vr::V0, vec, Vr::V1, true),
                        VecLane::I32x4 | VecLane::F32x4 | VecLane::I64x2 | VecLane::F64x2 => {
                            self.sink.vcmpequw(Vr::V0, vec, Vr::V1, true);
                        }
                    }
                    // CR6 bit 0 (IBM bit 24, LSB bit 7 of CR) = all lanes equal zero.
                    // CR6 bit 2 (IBM bit 26, LSB bit 5 of CR) = NO lane equals zero (all nonzero!).
                    // Single-field `mfocrf r0, 0x02` (CR6) avoids Cell PPE's full-CR serializing `mfcr`!
                    self.sink.mfocrf(Gpr::R0, 0x02);
                    if all_true {
                        // `vall_true`: all lanes != 0 -> CR6 bit 2 (LSB bit 5) == 1.
                        self.sink.rlwinm(dst, Gpr::R0, 27, 31, 31);
                    } else {
                        // `vany_true`: NOT all lanes == 0 -> CR6 bit 0 (LSB bit 7) == 0.
                        self.sink.rlwinm(dst, Gpr::R0, 25, 31, 31);
                        self.sink.xori(dst, dst, 1);
                    }
                }
            }

            Ppc64Inst::StoreOutgoingStackArg {
                slot_index,
                is_float,
                is_f32,
            } => {
                let off = self.layout.outgoing_stack_base + i32::from(slot_index) * 8;
                if is_float {
                    let src = Self::require_fpr(allocs, 0)?;
                    if is_f32 {
                        self.emit_add_offset(Gpr::R11, Gpr::SP, off + 4);
                        self.sink.stfs(src, 0, Gpr::R11);
                    } else {
                        self.emit_stfd_off(src, Gpr::SP, off);
                    }
                } else {
                    let src = Self::require_gpr(allocs, 0)?;
                    self.emit_std_off(src, Gpr::SP, off);
                }
            }

            Ppc64Inst::Call {
                target,
                indirect_op_idx,
                ..
            } => match target {
                CallTargetKind::SelfCall => {
                    let call_off = self.sink.len();
                    let rel = -(call_off as i32);
                    self.sink.bl(rel);
                    self.relocs.push(Ppc64Reloc {
                        offset: call_off,
                        kind: Ppc64RelocKind::SelfCallRel24,
                    });
                }
                CallTargetKind::Helper { index } => {
                    let patch_off = self.sink.len();
                    self.sink.load_imm64_patchable(Gpr::R12, 0);
                    self.relocs.push(Ppc64Reloc {
                        offset: patch_off,
                        kind: Ppc64RelocKind::HelperAddr64 { index },
                    });
                    self.emit_indirect_bctrl_from_r12();
                }
                CallTargetKind::Indirect => {
                    let op_idx = usize::from(indirect_op_idx.unwrap_or(0));
                    let callee = Self::require_gpr(allocs, op_idx)?;
                    self.sink.mr(Gpr::R12, callee);
                    self.emit_indirect_bctrl_from_r12();
                }
            },

            Ppc64Inst::Jump { target } => {
                self.emit_jump_to(target, next_block);
            }

            Ppc64Inst::BranchIf {
                is_64,
                then_target,
                else_target,
                likely_taken,
            } => {
                let cond = Self::require_gpr(allocs, 0)?;
                if is_64 {
                    self.sink.cmpdi(cond, 0);
                } else {
                    self.sink.cmpwi(cond, 0);
                }
                self.emit_cond_branch(
                    BranchCond::NE,
                    likely_taken,
                    then_target,
                    else_target,
                    next_block,
                );
            }

            Ppc64Inst::BranchIntCmp {
                kind,
                is_64,
                then_target,
                else_target,
                likely_taken,
            } => {
                let lhs = Self::require_gpr(allocs, 0)?;
                let rhs = Self::require_gpr(allocs, 1)?;
                self.emit_int_cmp(kind, is_64, lhs, rhs);
                self.emit_cond_branch(
                    kind.branch_cond(),
                    likely_taken,
                    then_target,
                    else_target,
                    next_block,
                );
            }

            Ppc64Inst::BranchIntCmpImm {
                kind,
                is_64,
                imm,
                then_target,
                else_target,
                likely_taken,
            } => {
                let lhs = Self::require_gpr(allocs, 0)?;
                if kind.is_unsigned() {
                    let ui = imm.cast_unsigned();
                    if is_64 {
                        self.sink.cmpldi(lhs, ui);
                    } else {
                        self.sink.cmplwi(lhs, ui);
                    }
                } else if is_64 {
                    self.sink.cmpdi(lhs, imm);
                } else {
                    self.sink.cmpwi(lhs, imm);
                }
                self.emit_cond_branch(
                    kind.branch_cond(),
                    likely_taken,
                    then_target,
                    else_target,
                    next_block,
                );
            }

            Ppc64Inst::JumpTable {
                default_target,
                targets,
            } => {
                let idx_reg = Self::require_gpr(allocs, 0)?;
                let len = targets.len();
                let jt_idx = self.jump_tables.len();
                self.jump_tables.push(JumpTableRecord { targets });

                // Unsigned 32-bit bounds check (`(idx as u32) >= len` -> `default_target`).
                if let Ok(ui) = u16::try_from(len) {
                    self.sink.cmplwi(idx_reg, ui);
                } else {
                    self.sink.load_imm64(Gpr::R11, len as u64);
                    self.sink.cmplw(idx_reg, Gpr::R11);
                }
                self.emit_single_cond_branch(BranchCond::GE, Some(false), default_target);
                // Interleave `rlwinm r12, idx, 2, 0, 29` (zero-extend 32-bit index + `<< 2` in 1 op)
                // directly into `mflr`'s 4-cycle Cell PPE shadow slot before `addis`/`addi`!
                self.sink.bcl_get_pc();
                let pc_base = self.sink.len();
                self.sink.mflr(Gpr::R11);
                self.sink.rlwinm(Gpr::R12, idx_reg, 2, 0, 29);
                let patch_at = self.sink.len();
                self.sink.addis(Gpr::R11, Gpr::R11, 0);
                self.sink.addi(Gpr::R11, Gpr::R11, 0);
                self.pool_fixups.push(PoolFixup {
                    pc_base,
                    patch_at,
                    target: PoolTarget::JumpTable(jt_idx),
                });
                self.sink.lwax(Gpr::R12, Gpr::R11, Gpr::R12);
                self.sink.add(Gpr::R12, Gpr::R11, Gpr::R12);
                self.sink.mtctr(Gpr::R12);
                self.sink.bctr();
            }

            Ppc64Inst::Return { .. } => {
                self.emit_epilogue();
            }

            Ppc64Inst::CondTrap {
                trap_if_zero,
                is_64,
            } => {
                let cond = Self::require_gpr(allocs, 0)?;
                if is_64 {
                    self.sink.cmpdi(cond, 0);
                } else {
                    self.sink.cmpwi(cond, 0);
                }
                // Skip the 4-byte `trap` (+8 bytes) when the trap condition does NOT hold;
                // hint likely-taken so Cell PPE predicts the normal non-trapping path.
                let skip_cond = if trap_if_zero {
                    BranchCond::NE
                } else {
                    BranchCond::EQ
                };
                self.sink.bc(skip_cond, Some(true), 8);
                self.sink.trap();
            }

            Ppc64Inst::Trap => {
                self.sink.trap();
            }
        }
        Ok(())
    }

    /// Emits indirect call to the target function pointer in `r12` following `ELFv1` (OPD) or
    /// `ELFv2` (direct entry point in `r12`) ABI.
    fn emit_indirect_bctrl_from_r12(&mut self) {
        match self.layout.abi {
            Ppc64Abi::ElfV1 => {
                // ELFv1 function pointer points to 24-byte OPD `{entry, toc, env}`.
                self.sink.ld(Gpr::R0, 0, Gpr::R12);
                self.sink.ld(Gpr::TOC, 8, Gpr::R12);
                self.sink.mtctr(Gpr::R0);
                self.sink.bctrl();
                self.emit_ld_off(Gpr::TOC, Gpr::SP, self.layout.toc_save_off);
            }
            Ppc64Abi::ElfV2 => {
                // ELFv2 function pointer is the direct global entry address (required in `r12`).
                // Callee's global entry prologue may clobber `r2`, so restore caller TOC after `bctrl`.
                self.sink.mtctr(Gpr::R12);
                self.sink.bctrl();
                self.emit_ld_off(Gpr::TOC, Gpr::SP, self.layout.toc_save_off);
            }
        }
    }

    fn emit_int_cmp(&mut self, kind: IntCmpKind, is_64: bool, lhs: Gpr, rhs: Gpr) {
        match (kind.is_unsigned(), is_64) {
            (false, false) => self.sink.cmpw(lhs, rhs),
            (false, true) => self.sink.cmpd(lhs, rhs),
            (true, false) => self.sink.cmplw(lhs, rhs),
            (true, true) => self.sink.cmpld(lhs, rhs),
        }
    }

    /// Extracts boolean `0` or `1` from CR0 according to `cond` using Power ISA 2.02 single-field
    /// `mfocrf r0, 0x80` (2 cycles on Cell PPE, avoiding full-CR serializing `mfcr`) + `rlwinm`.
    fn emit_cr_to_bool(&mut self, dst: Gpr, cond: BranchCond) {
        self.sink.mfocrf(Gpr::R0, 0x80);
        // CR0 occupies bits 0..3 of CR (IBM numbering) = MSB bits 31..28 of the 32-bit CR word:
        //   LT (bit 0) -> rotl 1,  mask bit 31
        //   GT (bit 1) -> rotl 2,  mask bit 31
        //   EQ (bit 2) -> rotl 3,  mask bit 31
        //   SO (bit 3) -> rotl 4,  mask bit 31
        let rot = (cond.bit as u8) + 1;
        self.sink.rlwinm(dst, Gpr::R0, rot, 31, 31);
        if !cond.branch_if_set {
            self.sink.xori(dst, dst, 1);
        }
    }

    fn emit_float_cmp(&mut self, kind: FloatCmpKind, dst: Gpr, lhs: Fpr, rhs: Fpr) {
        self.sink.fcmpu(lhs, rhs);
        self.sink.mfocrf(Gpr::R0, 0x80);
        // Extract CR0 bits into low 4 bits: LT=bit3, GT=bit2, EQ=bit1, UN/SO=bit0.
        // Specifically: `rlwinm r11, r0, 4, 28, 31` places `[LT, GT, EQ, SO]` into bits `[3,2,1,0]`!
        self.sink.rlwinm(Gpr::R11, Gpr::R0, 4, 28, 31);
        let mask: u16 = match kind {
            FloatCmpKind::Equal => 0b0010,
            FloatCmpKind::LessThan => 0b1000,
            FloatCmpKind::LessThanOrEqual => 0b1010,
            FloatCmpKind::GreaterThan => 0b0100,
            FloatCmpKind::GreaterThanOrEqual => 0b0110,
            FloatCmpKind::Unordered => 0b0001,
            FloatCmpKind::OrderedNotEqual => 0b1100,
            FloatCmpKind::NotEqual => 0b1101,
            FloatCmpKind::Ordered => 0b1110,
            FloatCmpKind::UnorderedOrEqual => 0b0011,
            FloatCmpKind::UnorderedOrLessThan => 0b1001,
            FloatCmpKind::UnorderedOrLessThanOrEqual => 0b1011,
            FloatCmpKind::UnorderedOrGreaterThan => 0b0101,
            FloatCmpKind::UnorderedOrGreaterThanOrEqual => 0b0111,
        };
        self.sink.andi_dot(Gpr::R11, Gpr::R11, mask);
        // Convert `(r11 != 0)` -> `0/1` branchlessly: `addic r0, r11, -1; subfe dst, r0, r11`?
        // Simpler: `cntlzd r11, r11; srdi dst, r11, 6` -> 1 iff r11 == 0, then `xori 1`!
        self.sink.cntlzd(Gpr::R11, Gpr::R11);
        self.sink.srdi(dst, Gpr::R11, 6);
        self.sink.xori(dst, dst, 1);
    }

    fn emit_alu_bin(&mut self, op: AluBinOp, dst: Gpr, lhs: Gpr, rhs: Gpr) {
        match op {
            AluBinOp::Add => self.sink.add(dst, lhs, rhs),
            AluBinOp::Sub => self.sink.subf(dst, rhs, lhs), // subf rt, ra, rb => rb - ra
            AluBinOp::Mul32 => self.sink.mullw(dst, lhs, rhs),
            AluBinOp::Mul64 => self.sink.mulld(dst, lhs, rhs),
            AluBinOp::Smulhi32 => self.sink.mulhw(dst, lhs, rhs),
            AluBinOp::Smulhi64 => self.sink.mulhd(dst, lhs, rhs),
            AluBinOp::Umulhi32 => self.sink.mulhwu(dst, lhs, rhs),
            AluBinOp::Umulhi64 => self.sink.mulhdu(dst, lhs, rhs),
            AluBinOp::Sdiv32 => self.sink.divw(dst, lhs, rhs),
            AluBinOp::Sdiv64 => self.sink.divd(dst, lhs, rhs),
            AluBinOp::Udiv32 => self.sink.divwu(dst, lhs, rhs),
            AluBinOp::Udiv64 => self.sink.divdu(dst, lhs, rhs),
            AluBinOp::Srem32 => {
                self.sink.divw(Gpr::R0, lhs, rhs);
                self.sink.mullw(Gpr::R0, Gpr::R0, rhs);
                self.sink.subf(dst, Gpr::R0, lhs);
            }
            AluBinOp::Srem64 => {
                self.sink.divd(Gpr::R0, lhs, rhs);
                self.sink.mulld(Gpr::R0, Gpr::R0, rhs);
                self.sink.subf(dst, Gpr::R0, lhs);
            }
            AluBinOp::Urem32 => {
                self.sink.divwu(Gpr::R0, lhs, rhs);
                self.sink.mullw(Gpr::R0, Gpr::R0, rhs);
                self.sink.subf(dst, Gpr::R0, lhs);
            }
            AluBinOp::Urem64 => {
                self.sink.divdu(Gpr::R0, lhs, rhs);
                self.sink.mulld(Gpr::R0, Gpr::R0, rhs);
                self.sink.subf(dst, Gpr::R0, lhs);
            }
            AluBinOp::And => self.sink.and(dst, lhs, rhs),
            AluBinOp::Or => self.sink.or(dst, lhs, rhs),
            AluBinOp::Xor => self.sink.xor(dst, lhs, rhs),
            // JVM/CLIF shifts wrap shift count mod 32/64; PowerPC shifts inspect 6/7 bits,
            // so mask explicitly with `andi.` first.
            AluBinOp::Shl32 => {
                self.sink.andi_dot(Gpr::R0, rhs, 31);
                self.sink.slw(dst, lhs, Gpr::R0);
            }
            AluBinOp::Shl64 => {
                self.sink.andi_dot(Gpr::R0, rhs, 63);
                self.sink.sld(dst, lhs, Gpr::R0);
            }
            AluBinOp::Ushr32 => {
                self.sink.andi_dot(Gpr::R0, rhs, 31);
                self.sink.srw(dst, lhs, Gpr::R0);
            }
            AluBinOp::Ushr64 => {
                self.sink.andi_dot(Gpr::R0, rhs, 63);
                self.sink.srd(dst, lhs, Gpr::R0);
            }
            AluBinOp::Sshr32 => {
                self.sink.andi_dot(Gpr::R0, rhs, 31);
                self.sink.sraw(dst, lhs, Gpr::R0);
            }
            AluBinOp::Sshr64 => {
                self.sink.andi_dot(Gpr::R0, rhs, 63);
                self.sink.srad(dst, lhs, Gpr::R0);
            }
            AluBinOp::Rotl32 => self.sink.rlwnm(dst, lhs, rhs, 0, 31),
            AluBinOp::Rotl64 => self.sink.rldcl(dst, lhs, rhs, 0),
            AluBinOp::Rotr32 => {
                self.sink.neg(Gpr::R0, rhs);
                self.sink.rlwnm(dst, lhs, Gpr::R0, 0, 31);
            }
            AluBinOp::Rotr64 => {
                self.sink.neg(Gpr::R0, rhs);
                self.sink.rldcl(dst, lhs, Gpr::R0, 0);
            }
            AluBinOp::Smin32
            | AluBinOp::Smin64
            | AluBinOp::Smax32
            | AluBinOp::Smax64
            | AluBinOp::Umin32
            | AluBinOp::Umin64
            | AluBinOp::Umax32
            | AluBinOp::Umax64 => {
                let (cond, is_64, unsigned) = match op {
                    AluBinOp::Smin32 => (BranchCond::LT, false, false),
                    AluBinOp::Smin64 => (BranchCond::LT, true, false),
                    AluBinOp::Smax32 => (BranchCond::GT, false, false),
                    AluBinOp::Smax64 => (BranchCond::GT, true, false),
                    AluBinOp::Umin32 => (BranchCond::LT, false, true),
                    AluBinOp::Umin64 => (BranchCond::LT, true, true),
                    AluBinOp::Umax32 => (BranchCond::GT, false, true),
                    _ => (BranchCond::GT, true, true),
                };
                match (unsigned, is_64) {
                    (false, false) => self.sink.cmpw(lhs, rhs),
                    (false, true) => self.sink.cmpd(lhs, rhs),
                    (true, false) => self.sink.cmplw(lhs, rhs),
                    (true, true) => self.sink.cmpld(lhs, rhs),
                }
                self.sink.mr(dst, lhs);
                self.sink.bc(cond, None, 8);
                self.sink.mr(dst, rhs);
            }
        }
    }

    fn emit_alu_imm(&mut self, op: AluImmOp, dst: Gpr, src: Gpr, imm: i64) {
        match op {
            AluImmOp::Add => {
                if let Ok(i32_val) = i32::try_from(imm) {
                    self.emit_add_offset(dst, src, i32_val);
                } else {
                    self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                    self.sink.add(dst, src, Gpr::R0);
                }
            }
            AluImmOp::And => {
                if let Ok(ui) = u16::try_from(imm) {
                    self.sink.andi_dot(dst, src, ui);
                } else {
                    self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                    self.sink.and(dst, src, Gpr::R0);
                }
            }
            AluImmOp::Or => {
                if let Ok(ui) = u16::try_from(imm) {
                    self.sink.ori(dst, src, ui);
                } else {
                    self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                    self.sink.or(dst, src, Gpr::R0);
                }
            }
            AluImmOp::Xor => {
                if let Ok(ui) = u16::try_from(imm) {
                    self.sink.xori(dst, src, ui);
                } else {
                    self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                    self.sink.xor(dst, src, Gpr::R0);
                }
            }
            AluImmOp::Mul => {
                if let Ok(si) = i16::try_from(imm) {
                    self.sink.mulli(dst, src, si);
                } else {
                    self.sink.load_imm64(Gpr::R0, imm.cast_unsigned());
                    self.sink.mulld(dst, src, Gpr::R0);
                }
            }
            AluImmOp::Shl32 => self.sink.slwi(dst, src, (imm as u8) & 31),
            AluImmOp::Shl64 => self.sink.sldi(dst, src, (imm as u8) & 63),
            AluImmOp::Ushr32 => self.sink.srwi(dst, src, (imm as u8) & 31),
            AluImmOp::Ushr64 => self.sink.srdi(dst, src, (imm as u8) & 63),
            AluImmOp::Sshr32 => self.sink.srawi(dst, src, (imm as u8) & 31),
            AluImmOp::Sshr64 => self.sink.sradi(dst, src, (imm as u8) & 63),
        }
    }

    fn emit_alu_un(&mut self, op: AluUnOp, dst: Gpr, src: Gpr) {
        match op {
            AluUnOp::Neg32 | AluUnOp::Neg64 => self.sink.neg(dst, src),
            AluUnOp::Abs32 => {
                self.sink.srawi(Gpr::R0, src, 31);
                self.sink.xor(dst, src, Gpr::R0);
                self.sink.subf(dst, Gpr::R0, dst);
            }
            AluUnOp::Abs64 => {
                self.sink.sradi(Gpr::R0, src, 63);
                self.sink.xor(dst, src, Gpr::R0);
                self.sink.subf(dst, Gpr::R0, dst);
            }
            AluUnOp::Bnot => self.sink.nor(dst, src, src),
            AluUnOp::Sext8 => self.sink.extsb(dst, src),
            AluUnOp::Sext16 => self.sink.extsh(dst, src),
            AluUnOp::Sext32 => self.sink.extsw(dst, src),
            AluUnOp::Zext8 => self.sink.rldicl(dst, src, 0, 56),
            AluUnOp::Zext16 => self.sink.rldicl(dst, src, 0, 48),
            AluUnOp::Zext32 => self.sink.rldicl(dst, src, 0, 32),
            AluUnOp::Clz32 => self.sink.cntlzw(dst, src),
            AluUnOp::Clz64 => self.sink.cntlzd(dst, src),
            AluUnOp::Ctz32 => {
                // Branchless ISA 2.02 ctz32: `addi t, x, -1; andc t, t, x; cntlzw t, t; subfic dst, t, 32`
                self.sink.addi(Gpr::R0, src, -1);
                self.sink.andc(Gpr::R0, Gpr::R0, src);
                self.sink.cntlzw(Gpr::R0, Gpr::R0);
                self.sink.subfic(dst, Gpr::R0, 32);
            }
            AluUnOp::Ctz64 => {
                self.sink.addi(Gpr::R0, src, -1);
                self.sink.andc(Gpr::R0, Gpr::R0, src);
                self.sink.cntlzd(Gpr::R0, Gpr::R0);
                self.sink.subfic(dst, Gpr::R0, 64);
            }
            AluUnOp::Popcnt32 => {
                // Pure SWAR popcnt32 (strictly PowerPC 970 / Cell PPE ISA 2.02 safe — no popcntw!).
                self.sink.rldicl(dst, src, 0, 32);
                self.sink.srwi(Gpr::R0, dst, 1);
                self.sink.load_imm64(Gpr::R11, 0x5555_5555);
                self.sink.and(Gpr::R0, Gpr::R0, Gpr::R11);
                self.sink.subf(dst, Gpr::R0, dst);
                self.sink.load_imm64(Gpr::R11, 0x3333_3333);
                self.sink.srwi(Gpr::R0, dst, 2);
                self.sink.and(dst, dst, Gpr::R11);
                self.sink.and(Gpr::R0, Gpr::R0, Gpr::R11);
                self.sink.add(dst, dst, Gpr::R0);
                self.sink.srwi(Gpr::R0, dst, 4);
                self.sink.add(dst, dst, Gpr::R0);
                self.sink.load_imm64(Gpr::R11, 0x0F0F_0F0F);
                self.sink.and(dst, dst, Gpr::R11);
                self.sink.load_imm64(Gpr::R11, 0x0101_0101);
                self.sink.mullw(dst, dst, Gpr::R11);
                self.sink.srwi(dst, dst, 24);
            }
            AluUnOp::Popcnt64 => {
                // Pure SWAR popcnt64 (strictly PowerPC 970 / Cell PPE ISA 2.02 safe — no popcntd!).
                self.sink.srdi(Gpr::R0, src, 1);
                self.sink.load_imm64(Gpr::R11, 0x5555_5555_5555_5555);
                self.sink.and(Gpr::R0, Gpr::R0, Gpr::R11);
                self.sink.subf(dst, Gpr::R0, src);
                self.sink.load_imm64(Gpr::R11, 0x3333_3333_3333_3333);
                self.sink.srdi(Gpr::R0, dst, 2);
                self.sink.and(dst, dst, Gpr::R11);
                self.sink.and(Gpr::R0, Gpr::R0, Gpr::R11);
                self.sink.add(dst, dst, Gpr::R0);
                self.sink.srdi(Gpr::R0, dst, 4);
                self.sink.add(dst, dst, Gpr::R0);
                self.sink.load_imm64(Gpr::R11, 0x0F0F_0F0F_0F0F_0F0F);
                self.sink.and(dst, dst, Gpr::R11);
                self.sink.load_imm64(Gpr::R11, 0x0101_0101_0101_0101);
                self.sink.mulld(dst, dst, Gpr::R11);
                self.sink.srdi(dst, dst, 56);
            }
            AluUnOp::Bswap16 => {
                self.sink.rlwinm(dst, src, 8, 16, 23);
                self.sink.rlwimi(dst, src, 24, 24, 31);
            }
            AluUnOp::Bswap32 => {
                self.sink.rlwinm(dst, src, 8, 0, 31);
                self.sink.rlwimi(dst, src, 24, 0, 7);
                self.sink.rlwimi(dst, src, 24, 16, 23);
            }
            AluUnOp::Bswap64 => {
                // Swap low 32 bits into high 32 of `dst`, high 32 bits into low 32 of `dst`.
                self.sink.rlwinm(Gpr::R0, src, 8, 0, 31);
                self.sink.rlwimi(Gpr::R0, src, 24, 0, 7);
                self.sink.rlwimi(Gpr::R0, src, 24, 16, 23);
                self.sink.srdi(Gpr::R11, src, 32);
                self.sink.rlwinm(dst, Gpr::R11, 8, 0, 31);
                self.sink.rlwimi(dst, Gpr::R11, 24, 0, 7);
                self.sink.rlwimi(dst, Gpr::R11, 24, 16, 23);
                self.sink.rldimi(dst, Gpr::R0, 32, 0);
            }
            AluUnOp::Bmask8 => {
                self.sink.rldicl(Gpr::R0, src, 0, 56);
                self.sink.subfic(Gpr::R0, Gpr::R0, 0);
                self.sink.subfe(dst, Gpr::R0, Gpr::R0);
            }
            AluUnOp::Bmask16 => {
                self.sink.rldicl(Gpr::R0, src, 0, 48);
                self.sink.subfic(Gpr::R0, Gpr::R0, 0);
                self.sink.subfe(dst, Gpr::R0, Gpr::R0);
            }
            AluUnOp::Bmask32 => {
                self.sink.rldicl(Gpr::R0, src, 0, 32);
                self.sink.subfic(Gpr::R0, Gpr::R0, 0);
                self.sink.subfe(dst, Gpr::R0, Gpr::R0);
            }
            AluUnOp::Bmask64 => {
                self.sink.subfic(Gpr::R0, src, 0);
                self.sink.subfe(dst, Gpr::R0, Gpr::R0);
            }
        }
    }

    fn emit_fp_bin(&mut self, op: FpBinOp, dst: Fpr, lhs: Fpr, rhs: Fpr) {
        match op {
            FpBinOp::Add32 => self.sink.fadds(dst, lhs, rhs),
            FpBinOp::Add64 => self.sink.fadd(dst, lhs, rhs),
            FpBinOp::Sub32 => self.sink.fsubs(dst, lhs, rhs),
            FpBinOp::Sub64 => self.sink.fsub(dst, lhs, rhs),
            FpBinOp::Mul32 => self.sink.fmuls(dst, lhs, rhs),
            FpBinOp::Mul64 => self.sink.fmul(dst, lhs, rhs),
            FpBinOp::Div32 => self.sink.fdivs(dst, lhs, rhs),
            FpBinOp::Div64 => self.sink.fdiv(dst, lhs, rhs),
            FpBinOp::Min32 | FpBinOp::Min64 | FpBinOp::Max32 | FpBinOp::Max64 => {
                debug_assert!(
                    dst != lhs && dst != rhs,
                    "emit_fp_bin Min/Max requires early_def dst distinct from lhs and rhs"
                );
                let is_min = matches!(op, FpBinOp::Min32 | FpBinOp::Min64);
                let is_f32 = matches!(op, FpBinOp::Min32 | FpBinOp::Max32);
                // NaN-propagating and signed-zero-exact IEEE-754 min/max:
                // - Unordered (NaN): `lhs + rhs` propagates canonical NaN.
                // - Equal (`±0.0` vs `±0.0` or finite equal): `fadd(lhs, rhs) == lhs` holds iff
                //   `lhs` is `±0.0` or `±Inf`, in which case `fmax = fadd(lhs, rhs)` and
                //   `fmin = -((-lhs) - rhs)` preserve IEEE-754 `-0.0` vs `+0.0` sign exactly!
                self.sink.fcmpu(lhs, rhs);
                let br_unord = self.sink.len();
                self.sink.bc(BranchCond::SO, Some(false), 0);
                let br_eq = self.sink.len();
                self.sink.bc(BranchCond::EQ, Some(false), 0);
                let want = if is_min {
                    BranchCond::LT
                } else {
                    BranchCond::GT
                };
                self.sink.fmr(dst, lhs);
                self.sink.bc(want, None, 8);
                self.sink.fmr(dst, rhs);
                let br_done_ord = self.sink.len();
                self.sink.b(0);

                let eq_off = self.sink.len();
                self.sink.patch_u32(
                    br_eq,
                    CodeSink::encode_bc(BranchCond::EQ, Some(false), (eq_off - br_eq) as i16),
                );
                if is_f32 {
                    self.sink.fadds(dst, lhs, rhs);
                } else {
                    self.sink.fadd(dst, lhs, rhs);
                }
                self.sink.fcmpu(dst, lhs);
                let br_done_eq = if is_min {
                    let br_nonzero = self.sink.len();
                    self.sink.bc(BranchCond::NE, None, 0);
                    self.sink.fneg(dst, lhs);
                    if is_f32 {
                        self.sink.fsubs(dst, dst, rhs);
                    } else {
                        self.sink.fsub(dst, dst, rhs);
                    }
                    self.sink.fneg(dst, dst);
                    let br_done_zero = self.sink.len();
                    self.sink.b(0);
                    let nonzero_off = self.sink.len();
                    self.sink.patch_u32(
                        br_nonzero,
                        CodeSink::encode_bc(
                            BranchCond::NE,
                            None,
                            (nonzero_off - br_nonzero) as i16,
                        ),
                    );
                    self.sink.fmr(dst, lhs);
                    let br_done_finite = self.sink.len();
                    self.sink.b(0);
                    (Some(br_done_zero), br_done_finite)
                } else {
                    let br_done_zero = self.sink.len();
                    self.sink.bc(BranchCond::EQ, None, 0);
                    self.sink.fmr(dst, lhs);
                    let br_done_finite = self.sink.len();
                    self.sink.b(0);
                    (Some(br_done_zero), br_done_finite)
                };

                let unord_off = self.sink.len();
                self.sink.patch_u32(
                    br_unord,
                    CodeSink::encode_bc(BranchCond::SO, Some(false), (unord_off - br_unord) as i16),
                );
                if is_f32 {
                    self.sink.fadds(dst, lhs, rhs);
                } else {
                    self.sink.fadd(dst, lhs, rhs);
                }
                let done_off = self.sink.len();
                self.sink.patch_u32(
                    br_done_ord,
                    CodeSink::encode_b((done_off - br_done_ord) as i32, false),
                );
                if let Some(br_z) = br_done_eq.0 {
                    if is_min {
                        self.sink
                            .patch_u32(br_z, CodeSink::encode_b((done_off - br_z) as i32, false));
                    } else {
                        self.sink.patch_u32(
                            br_z,
                            CodeSink::encode_bc(BranchCond::EQ, None, (done_off - br_z) as i16),
                        );
                    }
                }
                self.sink.patch_u32(
                    br_done_eq.1,
                    CodeSink::encode_b((done_off - br_done_eq.1) as i32, false),
                );
            }
        }
    }

    fn emit_load(
        &mut self,
        kind: LoadKind,
        base: Gpr,
        offset: i32,
        allocs: &[Allocation],
    ) -> Result<()> {
        match kind {
            LoadKind::U8
            | LoadKind::S8
            | LoadKind::U16
            | LoadKind::S16
            | LoadKind::U32
            | LoadKind::S32
            | LoadKind::I64 => {
                let dst = Self::require_gpr(allocs, 0)?;
                let (addr_reg, disp) = if let Ok(d) = i16::try_from(offset)
                    && (!matches!(kind, LoadKind::S32 | LoadKind::I64) || d.trailing_zeros() >= 2)
                {
                    (base, d)
                } else {
                    self.emit_add_offset(Gpr::R11, base, offset);
                    (Gpr::R11, 0)
                };
                match kind {
                    LoadKind::U8 => self.sink.lbz(dst, disp, addr_reg),
                    LoadKind::S8 => {
                        self.sink.lbz(dst, disp, addr_reg);
                        self.sink.extsb(dst, dst);
                    }
                    LoadKind::U16 => self.sink.lhz(dst, disp, addr_reg),
                    LoadKind::S16 => self.sink.lha(dst, disp, addr_reg),
                    LoadKind::U32 => self.sink.lwz(dst, disp, addr_reg),
                    LoadKind::S32 => self.sink.lwa(dst, disp, addr_reg),
                    _ => self.sink.ld(dst, disp, addr_reg),
                }
            }
            LoadKind::F32 | LoadKind::F64 => {
                let dst = Self::require_fpr(allocs, 0)?;
                let (addr_reg, disp) = if let Ok(d) = i16::try_from(offset) {
                    (base, d)
                } else {
                    self.emit_add_offset(Gpr::R11, base, offset);
                    (Gpr::R11, 0)
                };
                if matches!(kind, LoadKind::F32) {
                    self.sink.lfs(dst, disp, addr_reg);
                } else {
                    self.sink.lfd(dst, disp, addr_reg);
                }
            }
            // Single-instruction hardware little-endian byte-reversed loads (`lhbrx`/`lwbrx`)!
            LoadKind::LeU16 | LoadKind::LeS16 | LoadKind::LeU32 | LoadKind::LeS32 => {
                let dst = Self::require_gpr(allocs, 0)?;
                let (ra, rb) = if offset == 0 {
                    (Gpr::R0, base)
                } else {
                    self.sink
                        .load_imm64(Gpr::R11, i64::from(offset).cast_unsigned());
                    (base, Gpr::R11)
                };
                match kind {
                    LoadKind::LeU16 => self.sink.lhbrx(dst, ra, rb),
                    LoadKind::LeS16 => {
                        self.sink.lhbrx(dst, ra, rb);
                        self.sink.extsh(dst, dst);
                    }
                    LoadKind::LeU32 => self.sink.lwbrx(dst, ra, rb),
                    _ => {
                        self.sink.lwbrx(dst, ra, rb);
                        self.sink.extsw(dst, dst);
                    }
                }
            }
            LoadKind::LeI64 => {
                // Paired `lwbrx` (strictly ISA 2.02, NO Power7 `ldbrx`!):
                // `[base + offset + 0]` = low 32 bits, `[base + offset + 4]` = high 32 bits.
                let dst = Self::require_gpr(allocs, 0)?;
                self.emit_add_offset(Gpr::R11, base, offset);
                self.sink.lwbrx(Gpr::R0, Gpr::R0, Gpr::R11);
                self.sink.addi(Gpr::R11, Gpr::R11, 4);
                self.sink.lwbrx(dst, Gpr::R0, Gpr::R11);
                self.sink.sldi(dst, dst, 32);
                self.sink.or(dst, dst, Gpr::R0);
            }
            LoadKind::V128 => {
                // Page-fault-safe unaligned VMX load (`lvsl`/`lvx`/`vperm`): works for any alignment!
                let dst = Self::require_vr(allocs, 0)?;
                self.emit_add_offset(Gpr::R11, base, offset);
                self.sink.lvsl(Vr::V0, Gpr::R0, Gpr::R11);
                self.sink.lvx(dst, Gpr::R0, Gpr::R11);
                self.sink.addi(Gpr::R0, Gpr::R11, 15);
                self.sink.lvx(Vr::V1, Gpr::R0, Gpr::R0);
                self.sink.vperm(dst, dst, Vr::V1, Vr::V0);
            }
        }
        Ok(())
    }

    fn emit_store(
        &mut self,
        kind: StoreKind,
        base: Gpr,
        offset: i32,
        allocs: &[Allocation],
    ) -> Result<()> {
        match kind {
            StoreKind::I8 | StoreKind::I16 | StoreKind::I32 | StoreKind::I64 => {
                let val = Self::require_gpr(allocs, 0)?;
                let (addr_reg, disp) = if let Ok(d) = i16::try_from(offset)
                    && (!matches!(kind, StoreKind::I64) || d.trailing_zeros() >= 2)
                {
                    (base, d)
                } else {
                    self.emit_add_offset(Gpr::R11, base, offset);
                    (Gpr::R11, 0)
                };
                match kind {
                    StoreKind::I8 => self.sink.stb(val, disp, addr_reg),
                    StoreKind::I16 => self.sink.sth(val, disp, addr_reg),
                    StoreKind::I32 => self.sink.stw(val, disp, addr_reg),
                    _ => self.sink.std(val, disp, addr_reg),
                }
            }
            StoreKind::F32 | StoreKind::F64 => {
                let val = Self::require_fpr(allocs, 0)?;
                let (addr_reg, disp) = if let Ok(d) = i16::try_from(offset) {
                    (base, d)
                } else {
                    self.emit_add_offset(Gpr::R11, base, offset);
                    (Gpr::R11, 0)
                };
                if matches!(kind, StoreKind::F32) {
                    self.sink.stfs(val, disp, addr_reg);
                } else {
                    self.sink.stfd(val, disp, addr_reg);
                }
            }
            // Single-instruction hardware little-endian byte-reversed stores (`sthbrx`/`stwbrx`)!
            StoreKind::Le16 | StoreKind::Le32 => {
                let val = Self::require_gpr(allocs, 0)?;
                let (ra, rb) = if offset == 0 {
                    (Gpr::R0, base)
                } else {
                    self.sink
                        .load_imm64(Gpr::R11, i64::from(offset).cast_unsigned());
                    (base, Gpr::R11)
                };
                if matches!(kind, StoreKind::Le16) {
                    self.sink.sthbrx(val, ra, rb);
                } else {
                    self.sink.stwbrx(val, ra, rb);
                }
            }
            StoreKind::Le64 => {
                let val = Self::require_gpr(allocs, 0)?;
                self.emit_add_offset(Gpr::R11, base, offset);
                self.sink.stwbrx(val, Gpr::R0, Gpr::R11);
                self.sink.srdi(Gpr::R0, val, 32);
                self.sink.addi(Gpr::R11, Gpr::R11, 4);
                self.sink.stwbrx(Gpr::R0, Gpr::R0, Gpr::R11);
            }
            StoreKind::V128 => {
                // Fast aligned `stvx`, race-free 2×`std` fallback when address is only 8-byte aligned.
                let val = Self::require_vr(allocs, 0)?;
                self.emit_add_offset(Gpr::R11, base, offset);
                self.sink.andi_dot(Gpr::R0, Gpr::R11, 15);
                let br_unaligned = self.sink.len();
                self.sink.bc(BranchCond::NE, Some(false), 0);
                self.sink.stvx(val, Gpr::R0, Gpr::R11);
                let br_done = self.sink.len();
                self.sink.b(0);
                let unaligned_off = self.sink.len();
                self.sink.patch_u32(
                    br_unaligned,
                    CodeSink::encode_bc(
                        BranchCond::NE,
                        Some(false),
                        (unaligned_off - br_unaligned) as i16,
                    ),
                );
                let sc = self.layout.vec_scratch_off;
                debug_assert!(sc > 0, "Store::V128 requires allocated vec_scratch_off");
                self.emit_add_offset(Gpr::R12, Gpr::SP, sc);
                self.sink.stvx(val, Gpr::R0, Gpr::R12);
                self.sink.ld(Gpr::R0, 0, Gpr::R12);
                self.sink.std(Gpr::R0, 0, Gpr::R11);
                self.sink.ld(Gpr::R0, 8, Gpr::R12);
                self.sink.std(Gpr::R0, 8, Gpr::R11);
                let done_off = self.sink.len();
                self.sink.patch_u32(
                    br_done,
                    CodeSink::encode_b((done_off - br_done) as i32, false),
                );
            }
        }
        Ok(())
    }

    fn emit_vec_bin(
        &mut self,
        op: VecBinOp,
        lane: VecLane,
        dst: Vr,
        lhs: Vr,
        rhs: Vr,
    ) -> Result<()> {
        // Bitwise 128-bit ops are lane-agnostic native 1-cycle VMX instructions!
        match op {
            VecBinOp::And => {
                self.sink.vand(dst, lhs, rhs);
                return Ok(());
            }
            VecBinOp::AndNot => {
                self.sink.vandc(dst, lhs, rhs);
                return Ok(());
            }
            VecBinOp::Or => {
                self.sink.vor(dst, lhs, rhs);
                return Ok(());
            }
            VecBinOp::Xor => {
                self.sink.vxor(dst, lhs, rhs);
                return Ok(());
            }
            _ => {}
        }

        // Native Power ISA 2.02 VMX paths for `I8x16`, `I16x8`, `I32x4`, `F32x4`:
        match (op, lane) {
            (VecBinOp::Add, VecLane::I8x16) => self.sink.vaddubm(dst, lhs, rhs),
            (VecBinOp::Add, VecLane::I16x8) => self.sink.vadduhm(dst, lhs, rhs),
            (VecBinOp::Add, VecLane::I32x4) => self.sink.vadduwm(dst, lhs, rhs),
            (VecBinOp::Add, VecLane::F32x4) => self.sink.vaddfp(dst, lhs, rhs),
            (VecBinOp::Sub, VecLane::I8x16) => self.sink.vsububm(dst, lhs, rhs),
            (VecBinOp::Sub, VecLane::I16x8) => self.sink.vsubuhm(dst, lhs, rhs),
            (VecBinOp::Sub, VecLane::I32x4) => self.sink.vsubuwm(dst, lhs, rhs),
            (VecBinOp::Sub, VecLane::F32x4) => self.sink.vsubfp(dst, lhs, rhs),
            (VecBinOp::Mul, VecLane::F32x4) => {
                // `vmaddfp(dst, lhs, rhs, -0.0)` = exact IEEE-754 `lhs * rhs` (preserving -0.0).
                // Materialize `-0.0` (`0x8000_0000` in every word) in 2 VMX ops:
                // `vspltisw v1, -1` -> `0xFFFF_FFFF`; `vslw v1, v1, v1` -> `0x8000_0000`.
                self.sink.vspltisw(Vr::V1, -1);
                self.sink.vslw(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmaddfp(dst, lhs, rhs, Vr::V1);
            }
            (VecBinOp::SaddSat, VecLane::I8x16) => self.sink.vaddsbs(dst, lhs, rhs),
            (VecBinOp::SaddSat, VecLane::I16x8) => self.sink.vaddshs(dst, lhs, rhs),
            (VecBinOp::SaddSat, VecLane::I32x4) => self.sink.vaddsws(dst, lhs, rhs),
            (VecBinOp::UaddSat, VecLane::I8x16) => self.sink.vaddubs(dst, lhs, rhs),
            (VecBinOp::UaddSat, VecLane::I16x8) => self.sink.vadduhs(dst, lhs, rhs),
            (VecBinOp::UaddSat, VecLane::I32x4) => self.sink.vadduws(dst, lhs, rhs),
            (VecBinOp::SsubSat, VecLane::I8x16) => self.sink.vsubsbs(dst, lhs, rhs),
            (VecBinOp::SsubSat, VecLane::I16x8) => self.sink.vsubshs(dst, lhs, rhs),
            (VecBinOp::SsubSat, VecLane::I32x4) => self.sink.vsubsws(dst, lhs, rhs),
            (VecBinOp::UsubSat, VecLane::I8x16) => self.sink.vsububs(dst, lhs, rhs),
            (VecBinOp::UsubSat, VecLane::I16x8) => self.sink.vsubuhs(dst, lhs, rhs),
            (VecBinOp::UsubSat, VecLane::I32x4) => self.sink.vsubuws(dst, lhs, rhs),
            (VecBinOp::Smin, VecLane::I8x16) => self.sink.vminsb(dst, lhs, rhs),
            (VecBinOp::Smin, VecLane::I16x8) => self.sink.vminsh(dst, lhs, rhs),
            (VecBinOp::Smin, VecLane::I32x4) => self.sink.vminsw(dst, lhs, rhs),
            (VecBinOp::Smax, VecLane::I8x16) => self.sink.vmaxsb(dst, lhs, rhs),
            (VecBinOp::Smax, VecLane::I16x8) => self.sink.vmaxsh(dst, lhs, rhs),
            (VecBinOp::Smax, VecLane::I32x4) => self.sink.vmaxsw(dst, lhs, rhs),
            (VecBinOp::Umin, VecLane::I8x16) => self.sink.vminub(dst, lhs, rhs),
            (VecBinOp::Umin, VecLane::I16x8) => self.sink.vminuh(dst, lhs, rhs),
            (VecBinOp::Umin, VecLane::I32x4) => self.sink.vminuw(dst, lhs, rhs),
            (VecBinOp::Umax, VecLane::I8x16) => self.sink.vmaxub(dst, lhs, rhs),
            (VecBinOp::Umax, VecLane::I16x8) => self.sink.vmaxuh(dst, lhs, rhs),
            (VecBinOp::Umax, VecLane::I32x4) => self.sink.vmaxuw(dst, lhs, rhs),
            (VecBinOp::Fmin, VecLane::F32x4) => self.sink.vminfp(dst, lhs, rhs),
            (VecBinOp::Fmax, VecLane::F32x4) => self.sink.vmaxfp(dst, lhs, rhs),
            (VecBinOp::CmpEq, VecLane::I8x16) => self.sink.vcmpequb(dst, lhs, rhs, false),
            (VecBinOp::CmpEq, VecLane::I16x8) => self.sink.vcmpequh(dst, lhs, rhs, false),
            (VecBinOp::CmpEq, VecLane::I32x4) => self.sink.vcmpequw(dst, lhs, rhs, false),
            (VecBinOp::CmpEq, VecLane::F32x4) => self.sink.vcmpeqfp(dst, lhs, rhs, false),
            (VecBinOp::CmpGtS, VecLane::I8x16) => self.sink.vcmpgtsb(dst, lhs, rhs, false),
            (VecBinOp::CmpGtS, VecLane::I16x8) => self.sink.vcmpgtsh(dst, lhs, rhs, false),
            (VecBinOp::CmpGtS, VecLane::I32x4) => self.sink.vcmpgtsw(dst, lhs, rhs, false),
            (VecBinOp::CmpGtU, VecLane::I8x16) => self.sink.vcmpgtub(dst, lhs, rhs, false),
            (VecBinOp::CmpGtU, VecLane::I16x8) => self.sink.vcmpgtuh(dst, lhs, rhs, false),
            (VecBinOp::CmpGtU, VecLane::I32x4) => self.sink.vcmpgtuw(dst, lhs, rhs, false),
            (VecBinOp::CmpLtS, VecLane::I8x16) => self.sink.vcmpgtsb(dst, rhs, lhs, false),
            (VecBinOp::CmpLtS, VecLane::I16x8) => self.sink.vcmpgtsh(dst, rhs, lhs, false),
            (VecBinOp::CmpLtS, VecLane::I32x4) => self.sink.vcmpgtsw(dst, rhs, lhs, false),
            (VecBinOp::CmpLtU, VecLane::I8x16) => self.sink.vcmpgtub(dst, rhs, lhs, false),
            (VecBinOp::CmpLtU, VecLane::I16x8) => self.sink.vcmpgtuh(dst, rhs, lhs, false),
            (VecBinOp::CmpLtU, VecLane::I32x4) => self.sink.vcmpgtuw(dst, rhs, lhs, false),
            (VecBinOp::CmpGeF, VecLane::F32x4) => self.sink.vcmpgefp(dst, lhs, rhs, false),
            (VecBinOp::CmpGtF, VecLane::F32x4) => self.sink.vcmpgtfp(dst, lhs, rhs, false),
            // Scalarized lane-by-lane fallback for ISA 2.02 non-VMX ops (`I64x2`, `F64x2`,
            // integer `Mul`, `F32x4` IEEE `Div`) via 32-byte `vec_scratch_off`.
            _ => {
                self.emit_vec_bin_scalarized(op, lane, dst, lhs, rhs)?;
            }
        }
        Ok(())
    }

    fn emit_vec_bin_scalarized(
        &mut self,
        op: VecBinOp,
        lane: VecLane,
        dst: Vr,
        lhs: Vr,
        rhs: Vr,
    ) -> Result<()> {
        let sc = self.layout.vec_scratch_off;
        debug_assert!(
            sc > 0,
            "emit_vec_bin_scalarized ({op:?}, {lane:?}) requires allocated vec_scratch_off"
        );
        self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
        self.sink.stvx(lhs, Gpr::R0, Gpr::R11);
        self.sink.addi(Gpr::R12, Gpr::R11, 16);
        self.sink.stvx(rhs, Gpr::R0, Gpr::R12);

        match lane {
            VecLane::I64x2 => {
                for lane_i in 0..2i16 {
                    let off = lane_i * 8;
                    self.sink.ld(Gpr::R0, off, Gpr::R11);
                    self.sink.ld(Gpr::R12, off + 16, Gpr::R11);
                    match op {
                        VecBinOp::Add => self.sink.add(Gpr::R0, Gpr::R0, Gpr::R12),
                        VecBinOp::Sub => self.sink.subf(Gpr::R0, Gpr::R12, Gpr::R0),
                        VecBinOp::Mul => self.sink.mulld(Gpr::R0, Gpr::R0, Gpr::R12),
                        VecBinOp::Smin => {
                            self.sink.cmpd(Gpr::R0, Gpr::R12);
                            self.sink.bc(BranchCond::LT, None, 8);
                            self.sink.mr(Gpr::R0, Gpr::R12);
                        }
                        VecBinOp::Smax => {
                            self.sink.cmpd(Gpr::R0, Gpr::R12);
                            self.sink.bc(BranchCond::GT, None, 8);
                            self.sink.mr(Gpr::R0, Gpr::R12);
                        }
                        VecBinOp::Umin => {
                            self.sink.cmpld(Gpr::R0, Gpr::R12);
                            self.sink.bc(BranchCond::LT, None, 8);
                            self.sink.mr(Gpr::R0, Gpr::R12);
                        }
                        VecBinOp::Umax => {
                            self.sink.cmpld(Gpr::R0, Gpr::R12);
                            self.sink.bc(BranchCond::GT, None, 8);
                            self.sink.mr(Gpr::R0, Gpr::R12);
                        }
                        VecBinOp::CmpEq => {
                            self.sink.cmpd(Gpr::R0, Gpr::R12);
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::EQ, None, 8);
                            self.sink.li(Gpr::R0, 0);
                        }
                        VecBinOp::CmpGtS => {
                            self.sink.cmpd(Gpr::R0, Gpr::R12);
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::GT, None, 8);
                            self.sink.li(Gpr::R0, 0);
                        }
                        VecBinOp::CmpLtS => {
                            self.sink.cmpd(Gpr::R0, Gpr::R12);
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::LT, None, 8);
                            self.sink.li(Gpr::R0, 0);
                        }
                        VecBinOp::CmpGtU => {
                            self.sink.cmpld(Gpr::R0, Gpr::R12);
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::GT, None, 8);
                            self.sink.li(Gpr::R0, 0);
                        }
                        VecBinOp::CmpLtU => {
                            self.sink.cmpld(Gpr::R0, Gpr::R12);
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::LT, None, 8);
                            self.sink.li(Gpr::R0, 0);
                        }
                        _ => {
                            return Err(InternalError(format!(
                                "ppc64 emitter: unsupported I64x2 vector binary op {op:?}"
                            )));
                        }
                    }
                    self.sink.std(Gpr::R0, off, Gpr::R11);
                }
            }
            VecLane::I32x4 if matches!(op, VecBinOp::Mul) => {
                for lane_i in 0..4i16 {
                    let off = lane_i * 4;
                    self.sink.lwz(Gpr::R0, off, Gpr::R11);
                    self.sink.lwz(Gpr::R12, off + 16, Gpr::R11);
                    self.sink.mullw(Gpr::R0, Gpr::R0, Gpr::R12);
                    self.sink.stw(Gpr::R0, off, Gpr::R11);
                }
            }
            VecLane::I16x8 if matches!(op, VecBinOp::Mul) => {
                for lane_i in 0..8i16 {
                    let off = lane_i * 2;
                    self.sink.lhz(Gpr::R0, off, Gpr::R11);
                    self.sink.lhz(Gpr::R12, off + 16, Gpr::R11);
                    self.sink.mullw(Gpr::R0, Gpr::R0, Gpr::R12);
                    self.sink.sth(Gpr::R0, off, Gpr::R11);
                }
            }
            VecLane::I8x16 if matches!(op, VecBinOp::Mul) => {
                for lane_i in 0..16i16 {
                    self.sink.lbz(Gpr::R0, lane_i, Gpr::R11);
                    self.sink.lbz(Gpr::R12, lane_i + 16, Gpr::R11);
                    self.sink.mullw(Gpr::R0, Gpr::R0, Gpr::R12);
                    self.sink.stb(Gpr::R0, lane_i, Gpr::R11);
                }
            }
            VecLane::F32x4 if matches!(op, VecBinOp::Div) => {
                self.sink.stfd(Fpr::F1, -16, Gpr::SP);
                for lane_i in 0..4i16 {
                    let off = lane_i * 4;
                    self.sink.lfs(Fpr::F0, off, Gpr::R11);
                    self.sink.lfs(Fpr::F1, off + 16, Gpr::R11);
                    self.sink.fdivs(Fpr::F0, Fpr::F0, Fpr::F1);
                    self.sink.stfs(Fpr::F0, off, Gpr::R11);
                }
                self.sink.lfd(Fpr::F1, -16, Gpr::SP);
            }
            VecLane::F64x2 => {
                // Save F1 & F2 in PowerPC64 Linux red zone so `emit_fp_bin(Min64/Max64)` has
                // strictly distinct `(dst=F0, lhs=F1, rhs=F2)`.
                self.sink.stfd(Fpr::F1, -16, Gpr::SP);
                self.sink.stfd(Fpr(2), -24, Gpr::SP);
                for lane_i in 0..2i16 {
                    let off = lane_i * 8;
                    self.sink.lfd(Fpr::F1, off, Gpr::R11);
                    self.sink.lfd(Fpr(2), off + 16, Gpr::R11);
                    match op {
                        VecBinOp::Add => {
                            self.sink.fadd(Fpr::F0, Fpr::F1, Fpr(2));
                            self.sink.stfd(Fpr::F0, off, Gpr::R11);
                        }
                        VecBinOp::Sub => {
                            self.sink.fsub(Fpr::F0, Fpr::F1, Fpr(2));
                            self.sink.stfd(Fpr::F0, off, Gpr::R11);
                        }
                        VecBinOp::Mul => {
                            self.sink.fmul(Fpr::F0, Fpr::F1, Fpr(2));
                            self.sink.stfd(Fpr::F0, off, Gpr::R11);
                        }
                        VecBinOp::Div => {
                            self.sink.fdiv(Fpr::F0, Fpr::F1, Fpr(2));
                            self.sink.stfd(Fpr::F0, off, Gpr::R11);
                        }
                        VecBinOp::Fmin => {
                            self.emit_fp_bin(FpBinOp::Min64, Fpr::F0, Fpr::F1, Fpr(2));
                            self.sink.stfd(Fpr::F0, off, Gpr::R11);
                        }
                        VecBinOp::Fmax => {
                            self.emit_fp_bin(FpBinOp::Max64, Fpr::F0, Fpr::F1, Fpr(2));
                            self.sink.stfd(Fpr::F0, off, Gpr::R11);
                        }
                        VecBinOp::CmpEq => {
                            self.sink.fcmpu(Fpr::F1, Fpr(2));
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::EQ, None, 8);
                            self.sink.li(Gpr::R0, 0);
                            self.sink.std(Gpr::R0, off, Gpr::R11);
                        }
                        VecBinOp::CmpGtF => {
                            self.sink.fcmpu(Fpr::F1, Fpr(2));
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::GT, None, 8);
                            self.sink.li(Gpr::R0, 0);
                            self.sink.std(Gpr::R0, off, Gpr::R11);
                        }
                        VecBinOp::CmpGeF => {
                            // Unordered (NaN) sets SO (neither GT nor EQ) -> must return 0.
                            self.sink.fcmpu(Fpr::F1, Fpr(2));
                            self.sink.li(Gpr::R0, -1);
                            self.sink.bc(BranchCond::GT, None, 12);
                            self.sink.bc(BranchCond::EQ, None, 8);
                            self.sink.li(Gpr::R0, 0);
                            self.sink.std(Gpr::R0, off, Gpr::R11);
                        }
                        _ => {
                            return Err(InternalError(format!(
                                "ppc64 emitter: unsupported F64x2 vector binary op {op:?}"
                            )));
                        }
                    }
                }
                self.sink.lfd(Fpr(2), -24, Gpr::SP);
                self.sink.lfd(Fpr::F1, -16, Gpr::SP);
            }
            _ => {
                return Err(InternalError(format!(
                    "ppc64 emitter: unsupported vector binary op ({op:?}, {lane:?})"
                )));
            }
        }
        self.sink.lvx(dst, Gpr::R0, Gpr::R11);
        Ok(())
    }

    fn emit_vec_un(&mut self, op: VecUnOp, lane: VecLane, dst: Vr, src: Vr) -> Result<()> {
        match (op, lane) {
            (VecUnOp::Not, _) => self.sink.vnor(dst, src, src),
            (VecUnOp::Neg, VecLane::I8x16) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vsububm(dst, Vr::V1, src);
            }
            (VecUnOp::Neg, VecLane::I16x8) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vsubuhm(dst, Vr::V1, src);
            }
            (VecUnOp::Neg, VecLane::I32x4) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vsubuwm(dst, Vr::V1, src);
            }
            (VecUnOp::Neg, VecLane::F32x4) => {
                // Native VMX sign-bit flip (`0x8000_0000` in every 32-bit lane).
                self.sink.vspltisw(Vr::V1, -1);
                self.sink.vslw(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vxor(dst, src, Vr::V1);
            }
            (VecUnOp::Abs, VecLane::I8x16) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vsububm(Vr::V0, Vr::V1, src);
                self.sink.vmaxsb(dst, src, Vr::V0);
            }
            (VecUnOp::Abs, VecLane::I16x8) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vsubuhm(Vr::V0, Vr::V1, src);
                self.sink.vmaxsh(dst, src, Vr::V0);
            }
            (VecUnOp::Abs, VecLane::I32x4) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vsubuwm(Vr::V0, Vr::V1, src);
                self.sink.vmaxsw(dst, src, Vr::V0);
            }
            (VecUnOp::Abs, VecLane::F32x4) => {
                // Native VMX sign-bit clear (`src & !0x8000_0000`).
                self.sink.vspltisw(Vr::V1, -1);
                self.sink.vslw(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vandc(dst, src, Vr::V1);
            }
            (VecUnOp::SwidenLow, VecLane::I16x8) => self.sink.vupkhsb(dst, src),
            (VecUnOp::SwidenHigh, VecLane::I16x8) => self.sink.vupklsb(dst, src),
            (VecUnOp::SwidenLow, VecLane::I32x4) => self.sink.vupkhsh(dst, src),
            (VecUnOp::SwidenHigh, VecLane::I32x4) => self.sink.vupklsh(dst, src),
            (VecUnOp::UwidenLow, VecLane::I16x8) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmrghb(dst, Vr::V1, src);
            }
            (VecUnOp::UwidenHigh, VecLane::I16x8) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmrglb(dst, Vr::V1, src);
            }
            (VecUnOp::UwidenLow, VecLane::I32x4) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmrghh(dst, Vr::V1, src);
            }
            (VecUnOp::UwidenHigh, VecLane::I32x4) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmrglh(dst, Vr::V1, src);
            }
            (VecUnOp::UwidenLow, VecLane::I64x2) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmrghw(dst, Vr::V1, src);
            }
            (VecUnOp::UwidenHigh, VecLane::I64x2) => {
                self.sink.vxor(Vr::V1, Vr::V1, Vr::V1);
                self.sink.vmrglw(dst, Vr::V1, src);
            }
            _ => {
                // Scalarized fallback (`F32x4` sqrt, `F64x2` neg/abs/sqrt, `I64x2` neg/abs/swiden).
                let sc = self.layout.vec_scratch_off;
                debug_assert!(
                    sc > 0,
                    "emit_vec_un ({op:?}, {lane:?}) requires allocated vec_scratch_off"
                );
                self.emit_add_offset(Gpr::R11, Gpr::SP, sc);
                self.sink.stvx(src, Gpr::R0, Gpr::R11);
                match (op, lane) {
                    (VecUnOp::Sqrt, VecLane::F32x4) => {
                        for i in 0..4i16 {
                            self.sink.lfs(Fpr::F0, i * 4, Gpr::R11);
                            self.sink.fsqrts(Fpr::F0, Fpr::F0);
                            self.sink.stfs(Fpr::F0, i * 4, Gpr::R11);
                        }
                    }
                    (VecUnOp::Neg | VecUnOp::Abs | VecUnOp::Sqrt, VecLane::F64x2) => {
                        for i in 0..2i16 {
                            self.sink.lfd(Fpr::F0, i * 8, Gpr::R11);
                            match op {
                                VecUnOp::Neg => self.sink.fneg(Fpr::F0, Fpr::F0),
                                VecUnOp::Abs => self.sink.fabs(Fpr::F0, Fpr::F0),
                                _ => self.sink.fsqrt(Fpr::F0, Fpr::F0),
                            }
                            self.sink.stfd(Fpr::F0, i * 8, Gpr::R11);
                        }
                    }
                    (VecUnOp::Neg | VecUnOp::Abs, VecLane::I64x2) => {
                        for i in 0..2i16 {
                            self.sink.ld(Gpr::R0, i * 8, Gpr::R11);
                            if matches!(op, VecUnOp::Neg) {
                                self.sink.neg(Gpr::R0, Gpr::R0);
                            } else {
                                self.sink.sradi(Gpr::R12, Gpr::R0, 63);
                                self.sink.xor(Gpr::R0, Gpr::R0, Gpr::R12);
                                self.sink.subf(Gpr::R0, Gpr::R12, Gpr::R0);
                            }
                            self.sink.std(Gpr::R0, i * 8, Gpr::R11);
                        }
                    }
                    (VecUnOp::SwidenLow, VecLane::I64x2) => {
                        // Read both 32-bit lanes before overwriting bytes 0..15 with 64-bit lanes.
                        self.sink.lwa(Gpr::R0, 0, Gpr::R11);
                        self.sink.lwa(Gpr::R12, 4, Gpr::R11);
                        self.sink.std(Gpr::R0, 0, Gpr::R11);
                        self.sink.std(Gpr::R12, 8, Gpr::R11);
                    }
                    (VecUnOp::SwidenHigh, VecLane::I64x2) => {
                        self.sink.lwa(Gpr::R0, 8, Gpr::R11);
                        self.sink.lwa(Gpr::R12, 12, Gpr::R11);
                        self.sink.std(Gpr::R0, 0, Gpr::R11);
                        self.sink.std(Gpr::R12, 8, Gpr::R11);
                    }
                    _ => {
                        return Err(InternalError(format!(
                            "ppc64 emitter: unsupported vector unary op ({op:?}, {lane:?})"
                        )));
                    }
                }
                self.sink.lvx(dst, Gpr::R0, Gpr::R11);
            }
        }
        Ok(())
    }
}

/// Emits physical `PowerPC64` big-endian machine code from `vcode` + `regalloc2::Output`.
///
/// Defaults to compact 1-instruction conditional branches (`bc`) for functions up to ~2500 `VCode`
/// instructions and automatically retries with 2-instruction long branches (`bc !cond, +8; b`) if
/// any branch displacement exceeds `±32 KiB` (e.g., Tier-4 megamorphic bundles).
pub(crate) fn emit_vcode_to_ppc64(
    vcode: &Ppc64VCode,
    output: &Output,
    abi: Ppc64Abi,
) -> Result<CompiledPpc64Code> {
    let start_long = vcode.insts.len() > 2500;
    if let Some(compiled) = Emitter::new(vcode, output, abi, start_long).emit_all()? {
        return Ok(compiled);
    }
    Emitter::new(vcode, output, abi, true)
        .emit_all()?
        .ok_or_else(|| InternalError("ppc64 long-branch retry unexpectedly overflowed".to_owned()))
}
