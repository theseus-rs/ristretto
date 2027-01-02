//! Physical-register MIPS32 O32 LE (`PlayStation` 2 R5900 compatible) machine code emitter.
//!
//! Features:
//! - Hot-first / cold-tail block layout to keep hot JPC loops inside R5900's 16 KiB L1I cache
//! - R5900 straight-line dual-issue list scheduling (`schedule_straight_line_run`)
//! - Automatic branch & epilogue delay-slot filling (`can_fill_delay_slot`)
//! - R5900 short-loop BTAC erratum mitigation (all backward conditional branches >= 6 instructions)
//! - Position-independent trailing jump tables (zero data words inside executable L1I prefix)

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::missing_asserts_for_indexing,
    clippy::too_many_lines,
    reason = "low-level MIPS32 machine-code emitter manipulates dense indexed tables and fixed-width immediates"
)]

use super::encode::CodeSink;
use super::regs::Gpr;
use super::schedule::{analyze_ee_machine_code, can_fill_delay_slot, schedule_straight_line_run};
use super::vcode::{
    Alu32BinOp, Alu32ImmOp, Alu32UnOp, AtomicRmwKind, CallTargetKind, IntCmpKind, LoadKind32,
    MipsInst, MipsVCode, Shift64Kind, StoreKind32, alloc_gpr,
};
use super::{CompiledMipsCode, MipsReloc, MipsRelocKind};
use crate::Error::InternalError;
use crate::Result;
use regalloc2::{Allocation, Block, Edit, Inst, InstOrEdit, Output, PReg, RegClass};

/// MIPS32 O32 stack frame layout (8-byte aligned `$sp`).
struct FrameLayout {
    frame_size: i32,
    save_ra: bool,
    ra_off: i32,
    slot_offsets: Vec<i32>,
    spill_base: i32,
    saved_gprs: Vec<(Gpr, i32)>,
}

impl FrameLayout {
    fn compute(vcode: &MipsVCode, output: &Output) -> Self {
        let mut used_callee_saved = [false; 32];
        let mut mark = |preg: PReg| {
            if preg.class() == RegClass::Int
                && let Ok(hw) = u8::try_from(preg.hw_enc())
                && usize::from(hw) < 32
                && Gpr(hw).is_callee_saved()
            {
                used_callee_saved[usize::from(hw)] = true;
            }
        };
        for &alloc in &output.allocs {
            if let Some(p) = alloc.as_reg() {
                mark(p);
            }
        }
        for (_, edit) in &output.edits {
            let Edit::Move { from, to } = edit;
            if let Some(p) = from.as_reg() {
                mark(p);
            }
            if let Some(p) = to.as_reg() {
                mark(p);
            }
        }

        let uses_jump_table = vcode
            .insts
            .iter()
            .any(|i| matches!(i, MipsInst::JumpTable { .. }));
        let save_ra = vcode.has_calls || uses_jump_table;

        let saved_list: Vec<Gpr> = (16..=30u8)
            .filter(|&r| Gpr(r).is_callee_saved() && used_callee_saved[usize::from(r)])
            .map(Gpr)
            .collect();

        let needs_frame = save_ra
            || !vcode.stack_slots.is_empty()
            || output.num_spillslots > 0
            || !saved_list.is_empty()
            || vcode.max_outgoing_stack_bytes > 0;

        if !needs_frame {
            return Self {
                frame_size: 0,
                save_ra: false,
                ra_off: 0,
                slot_offsets: Vec::new(),
                spill_base: 0,
                saved_gprs: Vec::new(),
            };
        }

        let align_up = |v: i32, a: i32| (v + (a - 1)) & !(a - 1);

        // O32 outgoing argument home area (at least 16 bytes whenever `has_calls`).
        let mut cursor = if vcode.has_calls {
            (vcode.max_outgoing_stack_bytes as i32).max(16)
        } else {
            0
        };

        // Explicit CLIF stack slots.
        let mut slot_offsets = Vec::with_capacity(vcode.stack_slots.len());
        for slot in &vcode.stack_slots {
            let align = (1i32 << slot.align_shift.clamp(2, 4)).max(4);
            cursor = align_up(cursor, align);
            slot_offsets.push(cursor);
            cursor += slot.size as i32;
        }

        // Spill slots (4 bytes each).
        cursor = align_up(cursor, 4);
        let spill_base = cursor;
        cursor += (output.num_spillslots as i32) * 4;

        // Saved callee-saved GPRs + `$ra`.
        let mut saved_gprs = Vec::with_capacity(saved_list.len());
        for gpr in saved_list {
            saved_gprs.push((gpr, cursor));
            cursor += 4;
        }
        let ra_off = if save_ra {
            let off = cursor;
            cursor += 4;
            off
        } else {
            0
        };

        // O32 requires 8-byte aligned `$sp`.
        let frame_size = align_up(cursor, 8);
        Self {
            frame_size,
            save_ra,
            ra_off,
            slot_offsets,
            spill_base,
            saved_gprs,
        }
    }

    #[inline]
    const fn spill_offset(&self, slot: usize) -> i32 {
        self.spill_base + (slot as i32) * 4
    }
}

struct BranchFixup {
    offset: usize,
    target: Block,
    is_conditional: bool,
}

struct JumpTableFixup {
    pc_base_offset: usize,
    lui_ori_offset: usize,
    targets: Vec<Block>,
}

struct Emitter<'a> {
    vcode: &'a MipsVCode,
    output: &'a Output,
    frame: FrameLayout,
    sink: CodeSink,
    relocs: Vec<MipsReloc>,
    block_offsets: Vec<usize>,
    block_emitted: Vec<bool>,
    branch_fixups: Vec<BranchFixup>,
    jump_table_fixups: Vec<JumpTableFixup>,
    /// Start byte offset of the current straight-line run eligible for R5900 scheduling & delay-slot fill.
    sched_run_start: usize,
}

impl<'a> Emitter<'a> {
    fn new(vcode: &'a MipsVCode, output: &'a Output) -> Self {
        let frame = FrameLayout::compute(vcode, output);
        let n_blocks = vcode.blocks.len();
        Self {
            vcode,
            output,
            frame,
            sink: CodeSink::new(),
            relocs: Vec::new(),
            block_offsets: vec![0; n_blocks],
            block_emitted: vec![false; n_blocks],
            branch_fixups: Vec::new(),
            jump_table_fixups: Vec::new(),
            sched_run_start: 0,
        }
    }

    /// Runs the R5900 dual-issue list scheduler over the straight-line run `[sched_run_start..len]`,
    /// then resets `sched_run_start`.
    fn flush_sched_run(&mut self) {
        let start = self.sched_run_start;
        let end = self.sink.len();
        if end > start && (end - start).is_multiple_of(4) {
            let n = (end - start) / 4;
            if (3..=64).contains(&n) {
                let mut words = Vec::with_capacity(n);
                for i in 0..n {
                    words.push(self.sink.read_u32(start + i * 4));
                }
                schedule_straight_line_run(&mut words);
                for (i, w) in words.into_iter().enumerate() {
                    self.sink.patch_u32(start + i * 4, w);
                }
            }
        }
        self.sched_run_start = self.sink.len();
    }

    /// Schedules the preceding run, then emits `branch_word` and hoists the preceding ALU instruction
    /// into its delay slot whenever safe (`can_fill_delay_slot`). Returns the byte offset of the
    /// emitted branch instruction.
    fn emit_branch_smart(&mut self, branch_word: u32) -> usize {
        let run_start = self.sched_run_start;
        let cur_end = self.sink.len();
        if cur_end > run_start && (cur_end - run_start).is_multiple_of(4) {
            let n = (cur_end - run_start) / 4;
            if (3..=64).contains(&n) {
                let mut words = Vec::with_capacity(n);
                for i in 0..n {
                    words.push(self.sink.read_u32(run_start + i * 4));
                }
                schedule_straight_line_run(&mut words);
                for (i, w) in words.into_iter().enumerate() {
                    self.sink.patch_u32(run_start + i * 4, w);
                }
            }
        }
        // Only hoist if the previous instruction lies strictly within the current straight-line run
        // and does not touch any relocation byte offset.
        let prev_off = cur_end.saturating_sub(4);
        let has_reloc_at_prev = self
            .relocs
            .iter()
            .any(|r| prev_off >= r.offset && prev_off < r.offset + 8);
        if cur_end >= run_start + 4 && !has_reloc_at_prev {
            let prev_word = self.sink.read_u32(prev_off);
            if can_fill_delay_slot(prev_word, branch_word) {
                self.sink.patch_u32(prev_off, branch_word);
                self.sink.emit_u32(prev_word);
                self.sched_run_start = self.sink.len();
                return prev_off;
            }
        }
        let br_off = self.sink.len();
        self.sink.emit_u32(branch_word);
        self.sink.nop();
        self.sched_run_start = self.sink.len();
        br_off
    }

    /// Ensures a conditional branch targeting an already-emitted block (`target`) cannot violate
    /// the PS2 R5900 short-loop BTAC erratum (`<= 5` instructions).
    fn pad_for_r5900_short_loop(&mut self, target: Block) {
        if self.block_emitted[target.index()] {
            self.flush_sched_run();
            let target_off = self.block_offsets[target.index()];
            while self.sink.len().saturating_sub(target_off) < 24 {
                self.sink.nop();
            }
            self.sched_run_start = self.sink.len();
        }
    }

    /// Emits `addiu dst, base, offset` handling arbitrarily large 32-bit signed offsets via `$at`.
    fn emit_add_imm(&mut self, dst: Gpr, base: Gpr, offset: i32) {
        if offset == 0 {
            self.sink.mov(dst, base);
        } else if (-32768..=32767).contains(&offset) {
            self.sink.addiu(dst, base, offset as i16);
        } else {
            self.sink.load_imm32(Gpr::AT, offset as u32);
            self.sink.addu(dst, base, Gpr::AT);
        }
    }

    /// Loads `rt` from `[base + offset]`, materializing large offsets via `$at`.
    fn emit_load_offset(&mut self, kind: LoadKind32, rt: Gpr, base: Gpr, offset: i32) {
        self.emit_load_offset_aligned(kind, rt, base, offset, true);
    }

    /// Loads `rt` from `[base + offset]` with hardware unaligned support (`lwl`/`lwr` for 32-bit,
    /// byte-pair reassembly for 16-bit) when `!aligned` (prevents MIPS `SIGBUS` `AdEL`).
    fn emit_load_offset_aligned(
        &mut self,
        kind: LoadKind32,
        rt: Gpr,
        base: Gpr,
        offset: i32,
        aligned: bool,
    ) {
        let extra = if aligned || matches!(kind, LoadKind32::U8 | LoadKind32::S8) {
            0
        } else if matches!(kind, LoadKind32::I32) {
            3
        } else {
            1
        };
        let (eff_base, eff_off) = if (-32768..=(32767 - extra)).contains(&offset) {
            (base, offset as i16)
        } else {
            self.sink.load_imm32(Gpr::AT, offset as u32);
            self.sink.addu(Gpr::AT, base, Gpr::AT);
            (Gpr::AT, 0)
        };
        if aligned || matches!(kind, LoadKind32::U8 | LoadKind32::S8) {
            match kind {
                LoadKind32::U8 => self.sink.lbu(rt, eff_off, eff_base),
                LoadKind32::S8 => self.sink.lb(rt, eff_off, eff_base),
                LoadKind32::U16 => self.sink.lhu(rt, eff_off, eff_base),
                LoadKind32::S16 => self.sink.lh(rt, eff_off, eff_base),
                LoadKind32::I32 => self.sink.lw(rt, eff_off, eff_base),
            }
            return;
        }
        match kind {
            LoadKind32::I32 => {
                // Little-endian MIPS unaligned 32-bit load: `lwl dst, off+3(base); lwr dst, off(base)`.
                // Guard `rt == eff_base` via `$t8` so `lwl` cannot clobber the base register!
                if rt == eff_base {
                    self.sink.lwl(Gpr::T8, eff_off + 3, eff_base);
                    self.sink.lwr(Gpr::T8, eff_off, eff_base);
                    self.sink.mov(rt, Gpr::T8);
                } else {
                    self.sink.lwl(rt, eff_off + 3, eff_base);
                    self.sink.lwr(rt, eff_off, eff_base);
                }
            }
            LoadKind32::U16 => {
                // `$t9` (`regalloc2` scratch) + `$t8` avoid colliding with `eff_base == $at` or `rt == eff_base`.
                self.sink.lbu(Gpr::T9, eff_off, eff_base);
                self.sink.lbu(Gpr::T8, eff_off + 1, eff_base);
                self.sink.sll(Gpr::T8, Gpr::T8, 8);
                self.sink.or(rt, Gpr::T9, Gpr::T8);
            }
            LoadKind32::S16 => {
                self.sink.lbu(Gpr::T9, eff_off, eff_base);
                self.sink.lb(Gpr::T8, eff_off + 1, eff_base);
                self.sink.sll(Gpr::T8, Gpr::T8, 8);
                self.sink.or(rt, Gpr::T9, Gpr::T8);
            }
            LoadKind32::U8 | LoadKind32::S8 => {}
        }
    }

    /// Stores `rt` to `[base + offset]`, materializing large offsets via `$at` (never clobbers `rt`).
    fn emit_store_offset(&mut self, kind: StoreKind32, rt: Gpr, base: Gpr, offset: i32) {
        self.emit_store_offset_aligned(kind, rt, base, offset, true);
    }

    /// Stores `rt` to `[base + offset]` with hardware unaligned support (`swl`/`swr` for 32-bit,
    /// byte-pair stores for 16-bit) when `!aligned` (prevents MIPS `SIGBUS` `AdES`).
    fn emit_store_offset_aligned(
        &mut self,
        kind: StoreKind32,
        rt: Gpr,
        base: Gpr,
        offset: i32,
        aligned: bool,
    ) {
        let extra = if aligned || matches!(kind, StoreKind32::I8) {
            0
        } else if matches!(kind, StoreKind32::I32) {
            3
        } else {
            1
        };
        let (eff_base, eff_off) = if (-32768..=(32767 - extra)).contains(&offset) {
            (base, offset as i16)
        } else {
            self.sink.load_imm32(Gpr::AT, offset as u32);
            self.sink.addu(Gpr::AT, base, Gpr::AT);
            (Gpr::AT, 0)
        };
        if aligned || matches!(kind, StoreKind32::I8) {
            match kind {
                StoreKind32::I8 => self.sink.sb(rt, eff_off, eff_base),
                StoreKind32::I16 => self.sink.sh(rt, eff_off, eff_base),
                StoreKind32::I32 => self.sink.sw(rt, eff_off, eff_base),
            }
            return;
        }
        match kind {
            StoreKind32::I32 => {
                self.sink.swl(rt, eff_off + 3, eff_base);
                self.sink.swr(rt, eff_off, eff_base);
            }
            StoreKind32::I16 => {
                self.sink.sb(rt, eff_off, eff_base);
                self.sink.srl(Gpr::T8, rt, 8);
                self.sink.sb(Gpr::T8, eff_off + 1, eff_base);
            }
            StoreKind32::I8 => {}
        }
    }

    fn emit_prologue(&mut self) {
        let fs = self.frame.frame_size;
        if fs == 0 {
            return;
        }
        self.emit_add_imm(Gpr::SP, Gpr::SP, -fs);
        if self.frame.save_ra {
            self.emit_store_offset(StoreKind32::I32, Gpr::RA, Gpr::SP, self.frame.ra_off);
        }
        for i in 0..self.frame.saved_gprs.len() {
            let (gpr, off) = self.frame.saved_gprs[i];
            self.emit_store_offset(StoreKind32::I32, gpr, Gpr::SP, off);
        }
        self.flush_sched_run();
    }

    fn emit_epilogue_and_ret(&mut self) {
        let fs = self.frame.frame_size;
        if fs == 0 {
            let jr_ra = (31u32 << 21) | 0x08;
            let _ = self.emit_branch_smart(jr_ra);
            return;
        }
        self.flush_sched_run();
        if self.frame.save_ra {
            self.emit_load_offset(LoadKind32::I32, Gpr::RA, Gpr::SP, self.frame.ra_off);
        }
        for i in 0..self.frame.saved_gprs.len() {
            let (gpr, off) = self.frame.saved_gprs[i];
            self.emit_load_offset(LoadKind32::I32, gpr, Gpr::SP, off);
        }
        if (-32768..=32767).contains(&fs) {
            // Classic MIPS epilogue: hoist `addiu $sp, $sp, fs` directly into `jr $ra` delay slot!
            self.sink.jr(Gpr::RA);
            self.sink.addiu(Gpr::SP, Gpr::SP, fs as i16);
        } else {
            self.emit_add_imm(Gpr::SP, Gpr::SP, fs);
            self.sink.jr(Gpr::RA);
            self.sink.nop();
        }
        self.sched_run_start = self.sink.len();
    }

    fn emit_edit(&mut self, edit: &Edit) {
        let Edit::Move { from, to } = *edit;
        if from == to {
            return;
        }
        match (from.as_reg(), from.as_stack(), to.as_reg(), to.as_stack()) {
            (Some(s), None, Some(d), None) => {
                self.sink.mov(Gpr::from_preg(d), Gpr::from_preg(s));
            }
            (Some(s), None, None, Some(slot)) => {
                let off = self.frame.spill_offset(slot.index());
                self.emit_store_offset(StoreKind32::I32, Gpr::from_preg(s), Gpr::SP, off);
            }
            (None, Some(slot), Some(d), None) => {
                let off = self.frame.spill_offset(slot.index());
                self.emit_load_offset(LoadKind32::I32, Gpr::from_preg(d), Gpr::SP, off);
            }
            (None, Some(src_slot), None, Some(dst_slot)) => {
                let src_off = self.frame.spill_offset(src_slot.index());
                let dst_off = self.frame.spill_offset(dst_slot.index());
                self.emit_load_offset(LoadKind32::I32, Gpr::T8, Gpr::SP, src_off);
                self.emit_store_offset(StoreKind32::I32, Gpr::T8, Gpr::SP, dst_off);
            }
            _ => {}
        }
    }

    fn emit_jump(&mut self, target: Block, next_block: Option<Block>) {
        if next_block == Some(target) {
            self.flush_sched_run();
            return;
        }
        self.pad_for_r5900_short_loop(target);
        let b_word = 0x1000_0000u32; // `beq $0, $0, 0`
        let br_off = self.emit_branch_smart(b_word);
        self.branch_fixups.push(BranchFixup {
            offset: br_off,
            target,
            is_conditional: false,
        });
    }

    fn emit_cond_branch_word(&mut self, br_word: u32, target: Block) {
        self.pad_for_r5900_short_loop(target);
        let br_off = self.emit_branch_smart(br_word);
        self.branch_fixups.push(BranchFixup {
            offset: br_off,
            target,
            is_conditional: true,
        });
    }

    fn emit_cmp32(&mut self, kind: IntCmpKind, dst: Gpr, lhs: Gpr, rhs: Gpr) {
        match kind {
            IntCmpKind::Eq => {
                self.sink.xor(Gpr::AT, lhs, rhs);
                self.sink.sltiu(dst, Gpr::AT, 1);
            }
            IntCmpKind::Ne => {
                self.sink.xor(Gpr::AT, lhs, rhs);
                self.sink.sltu(dst, Gpr::ZERO, Gpr::AT);
            }
            IntCmpKind::Slt => self.sink.slt(dst, lhs, rhs),
            IntCmpKind::Ult => self.sink.sltu(dst, lhs, rhs),
            IntCmpKind::Sgt => self.sink.slt(dst, rhs, lhs),
            IntCmpKind::Ugt => self.sink.sltu(dst, rhs, lhs),
            IntCmpKind::Sle => {
                self.sink.slt(Gpr::AT, rhs, lhs);
                self.sink.xori(dst, Gpr::AT, 1);
            }
            IntCmpKind::Ule => {
                self.sink.sltu(Gpr::AT, rhs, lhs);
                self.sink.xori(dst, Gpr::AT, 1);
            }
            IntCmpKind::Sge => {
                self.sink.slt(Gpr::AT, lhs, rhs);
                self.sink.xori(dst, Gpr::AT, 1);
            }
            IntCmpKind::Uge => {
                self.sink.sltu(Gpr::AT, lhs, rhs);
                self.sink.xori(dst, Gpr::AT, 1);
            }
        }
    }

    fn emit_cmp64(&mut self, kind: IntCmpKind, dst: Gpr, al: Gpr, ah: Gpr, bl: Gpr, bh: Gpr) {
        match kind {
            IntCmpKind::Eq => {
                self.sink.xor(Gpr::AT, al, bl);
                self.sink.xor(Gpr::T8, ah, bh);
                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                self.sink.sltiu(dst, Gpr::AT, 1);
            }
            IntCmpKind::Ne => {
                self.sink.xor(Gpr::AT, al, bl);
                self.sink.xor(Gpr::T8, ah, bh);
                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                self.sink.sltu(dst, Gpr::ZERO, Gpr::AT);
            }
            IntCmpKind::Slt
            | IntCmpKind::Ult
            | IntCmpKind::Sgt
            | IntCmpKind::Ugt
            | IntCmpKind::Sle
            | IntCmpKind::Ule
            | IntCmpKind::Sge
            | IntCmpKind::Uge => {
                // Canonicalize to strict `<` (possibly swapping operands and/or inverting result).
                let (signed, swap, invert) = match kind {
                    IntCmpKind::Slt => (true, false, false),
                    IntCmpKind::Ult => (false, false, false),
                    IntCmpKind::Sgt => (true, true, false),
                    IntCmpKind::Ugt => (false, true, false),
                    IntCmpKind::Sle => (true, true, true),
                    IntCmpKind::Ule => (false, true, true),
                    IntCmpKind::Sge => (true, false, true),
                    IntCmpKind::Uge | IntCmpKind::Eq | IntCmpKind::Ne => (false, false, true),
                };
                let (xl, xh, yl, yh) = if swap {
                    (bl, bh, al, ah)
                } else {
                    (al, ah, bl, bh)
                };
                // Branchless 64-bit `<`:
                // `hi_lt = (xh < yh)`; `hi_eq = (xh == yh)`; `lo_lt = (xl <u yl)`
                // `res = hi_lt | (hi_eq & lo_lt)` (and `^ 1` if `invert`).
                if signed {
                    self.sink.slt(Gpr::AT, xh, yh);
                } else {
                    self.sink.sltu(Gpr::AT, xh, yh);
                }
                self.sink.xor(Gpr::T8, xh, yh);
                self.sink.sltiu(Gpr::T8, Gpr::T8, 1);
                // Safe even if `dst` aliases any input because inputs are only read before final write:
                // Use `dst` after reading `xl`/`yl`? No, if `dst` aliases `xh`/`yh`, we already finished reading `xh`/`yh`!
                // Wait: what if `dst` aliases `xl` or `yl`? `sltu dst, xl, yl` reads `xl`,`yl` FIRST then writes `dst`!
                self.sink.sltu(dst, xl, yl);
                self.sink.and(dst, dst, Gpr::T8);
                self.sink.or(dst, dst, Gpr::AT);
                if invert {
                    self.sink.xori(dst, dst, 1);
                }
            }
        }
    }

    fn emit_inst(
        &mut self,
        inst: Inst,
        allocs: &[Allocation],
        next_block: Option<Block>,
    ) -> Result<()> {
        match &self.vcode.insts[inst.index()] {
            MipsInst::ArgDef => {}

            MipsInst::LoadIncomingStackArg { byte_off } => {
                let dst = alloc_gpr(allocs[0]);
                let off = self
                    .frame
                    .frame_size
                    .checked_add(*byte_off)
                    .ok_or_else(|| {
                        InternalError("mips backend: incoming stack arg offset overflow".into())
                    })?;
                self.emit_load_offset(LoadKind32::I32, dst, Gpr::SP, off);
            }

            MipsInst::StoreOutgoingStackArg { byte_off } => {
                let src = alloc_gpr(allocs[0]);
                self.emit_store_offset(StoreKind32::I32, src, Gpr::SP, *byte_off);
            }

            MipsInst::Imm32 { val } => {
                let dst = alloc_gpr(allocs[0]);
                self.sink.load_imm32(dst, *val);
            }

            MipsInst::Mov => {
                let [a0, a1, ..] = allocs else {
                    return Err(InternalError("mips backend: Mov missing allocs".into()));
                };
                self.sink.mov(alloc_gpr(*a0), alloc_gpr(*a1));
            }

            MipsInst::StackAddr { slot, offset } => {
                let dst = alloc_gpr(allocs[0]);
                let total = self.frame.slot_offsets[*slot as usize]
                    .checked_add(*offset)
                    .ok_or_else(|| {
                        InternalError("mips backend: stack slot address offset overflow".into())
                    })?;
                self.emit_add_imm(dst, Gpr::SP, total);
            }

            MipsInst::Alu32Bin { op } => {
                let dst = alloc_gpr(allocs[0]);
                let lhs = alloc_gpr(allocs[1]);
                let rhs = alloc_gpr(allocs[2]);
                match op {
                    Alu32BinOp::Add => self.sink.addu(dst, lhs, rhs),
                    Alu32BinOp::Sub => self.sink.subu(dst, lhs, rhs),
                    Alu32BinOp::Mul => {
                        self.sink.mult(lhs, rhs);
                        self.sink.mflo(dst);
                    }
                    Alu32BinOp::Smulhi => {
                        self.sink.mult(lhs, rhs);
                        self.sink.mfhi(dst);
                    }
                    Alu32BinOp::Umulhi => {
                        self.sink.multu(lhs, rhs);
                        self.sink.mfhi(dst);
                    }
                    Alu32BinOp::Sdiv => {
                        self.sink.div(lhs, rhs);
                        self.sink.mflo(dst);
                    }
                    Alu32BinOp::Udiv => {
                        self.sink.divu(lhs, rhs);
                        self.sink.mflo(dst);
                    }
                    Alu32BinOp::Srem => {
                        self.sink.div(lhs, rhs);
                        self.sink.mfhi(dst);
                    }
                    Alu32BinOp::Urem => {
                        self.sink.divu(lhs, rhs);
                        self.sink.mfhi(dst);
                    }
                    Alu32BinOp::And => self.sink.and(dst, lhs, rhs),
                    Alu32BinOp::Or => self.sink.or(dst, lhs, rhs),
                    Alu32BinOp::Xor => self.sink.xor(dst, lhs, rhs),
                    Alu32BinOp::Shl => self.sink.sllv(dst, lhs, rhs),
                    Alu32BinOp::Ushr => self.sink.srlv(dst, lhs, rhs),
                    Alu32BinOp::Sshr => self.sink.srav(dst, lhs, rhs),
                    Alu32BinOp::Rotl => {
                        // `(lhs << (rhs & 31)) | (lhs >>u ((-rhs) & 31))`
                        self.sink.subu(Gpr::AT, Gpr::ZERO, rhs);
                        self.sink.sllv(Gpr::T8, lhs, rhs);
                        self.sink.srlv(Gpr::AT, lhs, Gpr::AT);
                        self.sink.or(dst, Gpr::T8, Gpr::AT);
                    }
                    Alu32BinOp::Rotr => {
                        self.sink.subu(Gpr::AT, Gpr::ZERO, rhs);
                        self.sink.srlv(Gpr::T8, lhs, rhs);
                        self.sink.sllv(Gpr::AT, lhs, Gpr::AT);
                        self.sink.or(dst, Gpr::T8, Gpr::AT);
                    }
                    Alu32BinOp::Smin => {
                        self.sink.slt(Gpr::AT, lhs, rhs);
                        if dst == lhs {
                            self.sink.movz(dst, rhs, Gpr::AT);
                        } else {
                            self.sink.mov(dst, rhs);
                            self.sink.movn(dst, lhs, Gpr::AT);
                        }
                    }
                    Alu32BinOp::Smax => {
                        self.sink.slt(Gpr::AT, rhs, lhs);
                        if dst == lhs {
                            self.sink.movz(dst, rhs, Gpr::AT);
                        } else {
                            self.sink.mov(dst, rhs);
                            self.sink.movn(dst, lhs, Gpr::AT);
                        }
                    }
                    Alu32BinOp::Umin => {
                        self.sink.sltu(Gpr::AT, lhs, rhs);
                        if dst == lhs {
                            self.sink.movz(dst, rhs, Gpr::AT);
                        } else {
                            self.sink.mov(dst, rhs);
                            self.sink.movn(dst, lhs, Gpr::AT);
                        }
                    }
                    Alu32BinOp::Umax => {
                        self.sink.sltu(Gpr::AT, rhs, lhs);
                        if dst == lhs {
                            self.sink.movz(dst, rhs, Gpr::AT);
                        } else {
                            self.sink.mov(dst, rhs);
                            self.sink.movn(dst, lhs, Gpr::AT);
                        }
                    }
                }
            }

            MipsInst::Alu32Imm { op, imm } => {
                let dst = alloc_gpr(allocs[0]);
                let lhs = alloc_gpr(allocs[1]);
                match op {
                    Alu32ImmOp::Add => self.emit_add_imm(dst, lhs, *imm),
                    Alu32ImmOp::And => self.sink.andi(dst, lhs, *imm as u16),
                    Alu32ImmOp::Or => self.sink.ori(dst, lhs, *imm as u16),
                    Alu32ImmOp::Xor => self.sink.xori(dst, lhs, *imm as u16),
                    Alu32ImmOp::Shl => self.sink.sll(dst, lhs, (*imm & 31) as u8),
                    Alu32ImmOp::Ushr => self.sink.srl(dst, lhs, (*imm & 31) as u8),
                    Alu32ImmOp::Sshr => self.sink.sra(dst, lhs, (*imm & 31) as u8),
                    Alu32ImmOp::Rotl => {
                        let k = (*imm & 31) as u8;
                        if k == 0 {
                            self.sink.mov(dst, lhs);
                        } else {
                            self.sink.sll(Gpr::AT, lhs, k);
                            self.sink.srl(Gpr::T8, lhs, 32 - k);
                            self.sink.or(dst, Gpr::AT, Gpr::T8);
                        }
                    }
                    Alu32ImmOp::Rotr => {
                        let k = (*imm & 31) as u8;
                        if k == 0 {
                            self.sink.mov(dst, lhs);
                        } else {
                            self.sink.srl(Gpr::AT, lhs, k);
                            self.sink.sll(Gpr::T8, lhs, 32 - k);
                            self.sink.or(dst, Gpr::AT, Gpr::T8);
                        }
                    }
                }
            }

            MipsInst::Alu32Un { op } => {
                let dst = alloc_gpr(allocs[0]);
                let src = alloc_gpr(allocs[1]);
                match op {
                    Alu32UnOp::Neg => self.sink.subu(dst, Gpr::ZERO, src),
                    Alu32UnOp::Abs => {
                        self.sink.sra(Gpr::AT, src, 31);
                        self.sink.xor(dst, src, Gpr::AT);
                        self.sink.subu(dst, dst, Gpr::AT);
                    }
                    Alu32UnOp::Bnot => self.sink.nor(dst, src, Gpr::ZERO),
                    Alu32UnOp::Bmask => {
                        // `0 -> 0`, `nonzero -> -1` (`0xFFFF_FFFF`).
                        self.sink.sltu(Gpr::AT, Gpr::ZERO, src);
                        self.sink.subu(dst, Gpr::ZERO, Gpr::AT);
                    }
                    Alu32UnOp::Sext8 => {
                        self.sink.sll(dst, src, 24);
                        self.sink.sra(dst, dst, 24);
                    }
                    Alu32UnOp::Sext16 => {
                        self.sink.sll(dst, src, 16);
                        self.sink.sra(dst, dst, 16);
                    }
                    Alu32UnOp::Zext8 => self.sink.andi(dst, src, 0x00FF),
                    Alu32UnOp::Zext16 => self.sink.andi(dst, src, 0xFFFF),
                    Alu32UnOp::Bswap16 => {
                        // `((x & 0xFF) << 8) | ((x >> 8) & 0xFF)`
                        self.sink.andi(Gpr::AT, src, 0x00FF);
                        self.sink.sll(Gpr::AT, Gpr::AT, 8);
                        self.sink.srl(Gpr::T8, src, 8);
                        self.sink.andi(Gpr::T8, Gpr::T8, 0x00FF);
                        self.sink.or(dst, Gpr::AT, Gpr::T8);
                    }
                    Alu32UnOp::Bswap32 => {
                        // Pure MIPS I/II/III 32-bit bswap (no MIPS32r2 `wsbh`/`rotr`):
                        // b0->b3, b3->b0, b1->b2, b2->b1
                        self.sink.srl(Gpr::AT, src, 24); // byte 3 -> 0
                        self.sink.sll(Gpr::T8, src, 24); // byte 0 -> 3
                        self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                        self.sink.andi(Gpr::T8, src, 0xFF00); // byte 1
                        self.sink.sll(Gpr::T8, Gpr::T8, 8); // byte 1 -> 2
                        self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                        self.sink.srl(Gpr::T8, src, 8);
                        self.sink.andi(Gpr::T8, Gpr::T8, 0xFF00); // byte 2 -> 1
                        self.sink.or(dst, Gpr::AT, Gpr::T8);
                    }
                }
            }

            MipsInst::Add64 => {
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let al = alloc_gpr(allocs[2]);
                let ah = alloc_gpr(allocs[3]);
                let bl = alloc_gpr(allocs[4]);
                let bh = alloc_gpr(allocs[5]);
                // Compute into `$at` (lo) and `$t8` (carry) first so aliasing with `dl`/`dh` is 100% safe!
                self.sink.addu(Gpr::AT, al, bl);
                self.sink.sltu(Gpr::T8, Gpr::AT, al);
                self.sink.addu(dh, ah, bh);
                self.sink.addu(dh, dh, Gpr::T8);
                self.sink.mov(dl, Gpr::AT);
            }

            MipsInst::Sub64 => {
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let al = alloc_gpr(allocs[2]);
                let ah = alloc_gpr(allocs[3]);
                let bl = alloc_gpr(allocs[4]);
                let bh = alloc_gpr(allocs[5]);
                self.sink.sltu(Gpr::T8, al, bl);
                self.sink.subu(Gpr::AT, al, bl);
                self.sink.subu(dh, ah, bh);
                self.sink.subu(dh, dh, Gpr::T8);
                self.sink.mov(dl, Gpr::AT);
            }

            MipsInst::Mul64 => {
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let al = alloc_gpr(allocs[2]);
                let ah = alloc_gpr(allocs[3]);
                let bl = alloc_gpr(allocs[4]);
                let bh = alloc_gpr(allocs[5]);
                // `lo = (al * bl).lo`, `hi = (al * bl).hi + al * bh + ah * bl`
                self.sink.multu(al, bl);
                self.sink.mfhi(Gpr::T8);
                self.sink.multu(al, bh);
                self.sink.mflo(Gpr::AT);
                self.sink.addu(Gpr::T8, Gpr::T8, Gpr::AT);
                self.sink.multu(ah, bl);
                self.sink.mflo(Gpr::AT);
                self.sink.addu(Gpr::T8, Gpr::T8, Gpr::AT);
                // Recompute low product (or compute `mflo` before second `multu` if `dl` doesn't alias inputs).
                self.sink.multu(al, bl);
                self.sink.mflo(dl);
                self.sink.mov(dh, Gpr::T8);
            }

            MipsInst::Shift64Imm { kind, amt } => {
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let al = alloc_gpr(allocs[2]);
                let ah = alloc_gpr(allocs[3]);
                let k = *amt & 63;
                if k == 0 {
                    // Safe parallel copy in case `dl == ah` or `dh == al`
                    self.sink.mov(Gpr::AT, al);
                    self.sink.mov(dh, ah);
                    self.sink.mov(dl, Gpr::AT);
                } else {
                    match kind {
                        Shift64Kind::Shl => {
                            if k < 32 {
                                self.sink.sll(Gpr::AT, ah, k);
                                self.sink.srl(Gpr::T8, al, 32 - k);
                                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                                self.sink.sll(dl, al, k);
                                self.sink.mov(dh, Gpr::AT);
                            } else {
                                self.sink.sll(dh, al, k - 32);
                                self.sink.mov(dl, Gpr::ZERO);
                            }
                        }
                        Shift64Kind::Ushr => {
                            if k < 32 {
                                self.sink.srl(Gpr::AT, al, k);
                                self.sink.sll(Gpr::T8, ah, 32 - k);
                                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                                self.sink.srl(dh, ah, k);
                                self.sink.mov(dl, Gpr::AT);
                            } else {
                                self.sink.srl(dl, ah, k - 32);
                                self.sink.mov(dh, Gpr::ZERO);
                            }
                        }
                        Shift64Kind::Sshr => {
                            if k < 32 {
                                self.sink.srl(Gpr::AT, al, k);
                                self.sink.sll(Gpr::T8, ah, 32 - k);
                                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                                self.sink.sra(dh, ah, k);
                            } else {
                                self.sink.sra(Gpr::AT, ah, k - 32);
                                self.sink.sra(dh, ah, 31);
                            }
                            self.sink.mov(dl, Gpr::AT);
                        }
                        Shift64Kind::Rotl => {
                            let (lo_src, hi_src, s) = if k < 32 {
                                (al, ah, k)
                            } else {
                                (ah, al, k - 32)
                            };
                            if s == 0 {
                                self.sink.mov(Gpr::AT, lo_src);
                                self.sink.mov(dh, hi_src);
                            } else {
                                self.sink.sll(Gpr::AT, lo_src, s);
                                self.sink.srl(Gpr::T8, hi_src, 32 - s);
                                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                                self.sink.sll(Gpr::T8, hi_src, s);
                                self.sink.srl(dh, lo_src, 32 - s);
                                self.sink.or(dh, Gpr::T8, dh);
                            }
                            self.sink.mov(dl, Gpr::AT);
                        }
                        Shift64Kind::Rotr => {
                            let k_left = (64 - k) & 63;
                            let (lo_src, hi_src, s) = if k_left < 32 {
                                (al, ah, k_left)
                            } else {
                                (ah, al, k_left - 32)
                            };
                            if s == 0 {
                                self.sink.mov(Gpr::AT, lo_src);
                                self.sink.mov(dh, hi_src);
                            } else {
                                self.sink.sll(Gpr::AT, lo_src, s);
                                self.sink.srl(Gpr::T8, hi_src, 32 - s);
                                self.sink.or(Gpr::AT, Gpr::AT, Gpr::T8);
                                self.sink.sll(Gpr::T8, hi_src, s);
                                self.sink.srl(dh, lo_src, 32 - s);
                                self.sink.or(dh, Gpr::T8, dh);
                            }
                            self.sink.mov(dl, Gpr::AT);
                        }
                    }
                }
            }

            MipsInst::Shift64 { kind } => {
                self.flush_sched_run();
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let al = alloc_gpr(allocs[2]);
                let ah = alloc_gpr(allocs[3]);
                let sh = alloc_gpr(allocs[4]);
                self.emit_shift64_var(*kind, dl, dh, al, ah, sh);
                self.sched_run_start = self.sink.len();
            }

            MipsInst::Cmp32 { kind } => {
                let dst = alloc_gpr(allocs[0]);
                let lhs = alloc_gpr(allocs[1]);
                let rhs = alloc_gpr(allocs[2]);
                self.emit_cmp32(*kind, dst, lhs, rhs);
            }

            MipsInst::Cmp64 { kind } => {
                let dst = alloc_gpr(allocs[0]);
                let al = alloc_gpr(allocs[1]);
                let ah = alloc_gpr(allocs[2]);
                let bl = alloc_gpr(allocs[3]);
                let bh = alloc_gpr(allocs[4]);
                self.emit_cmp64(*kind, dst, al, ah, bl, bh);
            }

            MipsInst::Select32 => {
                let dst = alloc_gpr(allocs[0]);
                let cond = alloc_gpr(allocs[1]);
                let tv = alloc_gpr(allocs[2]);
                let fv = alloc_gpr(allocs[3]);
                if dst != cond && dst != tv {
                    self.sink.mov(dst, fv);
                    self.sink.movn(dst, tv, cond);
                } else if dst != cond && dst != fv {
                    self.sink.mov(dst, tv);
                    self.sink.movz(dst, fv, cond);
                } else {
                    self.sink.mov(Gpr::AT, fv);
                    self.sink.movn(Gpr::AT, tv, cond);
                    self.sink.mov(dst, Gpr::AT);
                }
            }

            MipsInst::Load32 {
                kind,
                offset,
                aligned,
            } => {
                let dst = alloc_gpr(allocs[0]);
                let base = alloc_gpr(allocs[1]);
                self.emit_load_offset_aligned(*kind, dst, base, *offset, *aligned);
            }

            MipsInst::Store32 {
                kind,
                offset,
                aligned,
            } => {
                let val = alloc_gpr(allocs[0]);
                let base = alloc_gpr(allocs[1]);
                self.emit_store_offset_aligned(*kind, val, base, *offset, *aligned);
            }

            MipsInst::Load64 { offset, aligned } => {
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let base = alloc_gpr(allocs[2]);
                let hi_off = offset.wrapping_add(4);
                if dl == base {
                    // Load `hi` first before overwriting `base` (`dl`)!
                    self.emit_load_offset_aligned(LoadKind32::I32, dh, base, hi_off, *aligned);
                    self.emit_load_offset_aligned(LoadKind32::I32, dl, base, *offset, *aligned);
                } else {
                    self.emit_load_offset_aligned(LoadKind32::I32, dl, base, *offset, *aligned);
                    self.emit_load_offset_aligned(LoadKind32::I32, dh, base, hi_off, *aligned);
                }
            }

            MipsInst::Store64 { offset, aligned } => {
                let vl = alloc_gpr(allocs[0]);
                let vh = alloc_gpr(allocs[1]);
                let base = alloc_gpr(allocs[2]);
                let hi_off = offset.wrapping_add(4);
                self.emit_store_offset_aligned(StoreKind32::I32, vl, base, *offset, *aligned);
                self.emit_store_offset_aligned(StoreKind32::I32, vh, base, hi_off, *aligned);
            }

            MipsInst::StackLoad32 { slot, offset } => {
                let dst = alloc_gpr(allocs[0]);
                let off = self.frame.slot_offsets[*slot as usize]
                    .checked_add(*offset)
                    .ok_or_else(|| {
                        InternalError("mips backend: StackLoad32 offset overflow".into())
                    })?;
                self.emit_load_offset(LoadKind32::I32, dst, Gpr::SP, off);
            }

            MipsInst::StackStore32 { slot, offset } => {
                let val = alloc_gpr(allocs[0]);
                let off = self.frame.slot_offsets[*slot as usize]
                    .checked_add(*offset)
                    .ok_or_else(|| {
                        InternalError("mips backend: StackStore32 offset overflow".into())
                    })?;
                self.emit_store_offset(StoreKind32::I32, val, Gpr::SP, off);
            }

            MipsInst::StackLoad64 { slot, offset } => {
                let dl = alloc_gpr(allocs[0]);
                let dh = alloc_gpr(allocs[1]);
                let off = self.frame.slot_offsets[*slot as usize]
                    .checked_add(*offset)
                    .ok_or_else(|| {
                        InternalError("mips backend: StackLoad64 offset overflow".into())
                    })?;
                let hi_off = off.checked_add(4).ok_or_else(|| {
                    InternalError("mips backend: StackLoad64 high offset overflow".into())
                })?;
                self.emit_load_offset(LoadKind32::I32, dl, Gpr::SP, off);
                self.emit_load_offset(LoadKind32::I32, dh, Gpr::SP, hi_off);
            }

            MipsInst::StackStore64 { slot, offset } => {
                let vl = alloc_gpr(allocs[0]);
                let vh = alloc_gpr(allocs[1]);
                let off = self.frame.slot_offsets[*slot as usize]
                    .checked_add(*offset)
                    .ok_or_else(|| {
                        InternalError("mips backend: StackStore64 offset overflow".into())
                    })?;
                let hi_off = off.checked_add(4).ok_or_else(|| {
                    InternalError("mips backend: StackStore64 high offset overflow".into())
                })?;
                self.emit_store_offset(StoreKind32::I32, vl, Gpr::SP, off);
                self.emit_store_offset(StoreKind32::I32, vh, Gpr::SP, hi_off);
            }

            MipsInst::Fence => {
                self.flush_sched_run();
                self.sink.sync();
                self.sched_run_start = self.sink.len();
            }

            MipsInst::AtomicLoad32 {
                bytes,
                acquire_only,
            } => {
                self.flush_sched_run();
                let dst = alloc_gpr(allocs[0]);
                let addr = alloc_gpr(allocs[1]);
                let kind = match bytes {
                    1 => LoadKind32::U8,
                    2 => LoadKind32::U16,
                    _ => LoadKind32::I32,
                };
                if !*acquire_only {
                    self.sink.sync();
                }
                self.emit_load_offset(kind, dst, addr, 0);
                self.sink.sync();
                self.sched_run_start = self.sink.len();
            }

            MipsInst::AtomicStore32 { bytes } => {
                self.flush_sched_run();
                let val = alloc_gpr(allocs[0]);
                let addr = alloc_gpr(allocs[1]);
                let kind = match bytes {
                    1 => StoreKind32::I8,
                    2 => StoreKind32::I16,
                    _ => StoreKind32::I32,
                };
                self.sink.sync();
                self.emit_store_offset(kind, val, addr, 0);
                self.sink.sync();
                self.sched_run_start = self.sink.len();
            }

            MipsInst::AtomicCas32 { bytes } => {
                self.flush_sched_run();
                let dst = alloc_gpr(allocs[0]);
                let addr = alloc_gpr(allocs[1]);
                let exp = alloc_gpr(allocs[2]);
                let new_v = alloc_gpr(allocs[3]);
                self.emit_atomic_cas32(*bytes, dst, addr, exp, new_v);
                self.sched_run_start = self.sink.len();
            }

            MipsInst::AtomicRmw32 { op, bytes } => {
                self.flush_sched_run();
                let dst = alloc_gpr(allocs[0]);
                let addr = alloc_gpr(allocs[1]);
                let val = alloc_gpr(allocs[2]);
                let subword_tmps =
                    (*bytes < 4).then(|| (alloc_gpr(allocs[3]), alloc_gpr(allocs[4])));
                self.emit_atomic_rmw32(*op, *bytes, dst, addr, val, subword_tmps)?;
                self.sched_run_start = self.sink.len();
            }

            MipsInst::Call { target, .. } => {
                self.flush_sched_run();
                match *target {
                    CallTargetKind::Helper(index) => {
                        let off = self.sink.len();
                        self.sink.load_imm32_patchable(Gpr::T9, 0);
                        self.relocs.push(MipsReloc {
                            offset: off,
                            kind: MipsRelocKind::HelperAddr32 { index },
                        });
                        self.sink.jalr(Gpr::T9);
                        self.sink.nop();
                    }
                    CallTargetKind::Builtin(builtin) => {
                        let off = self.sink.len();
                        self.sink.load_imm32_patchable(Gpr::T9, 0);
                        self.relocs.push(MipsReloc {
                            offset: off,
                            kind: MipsRelocKind::BuiltinAddr32 { builtin },
                        });
                        self.sink.jalr(Gpr::T9);
                        self.sink.nop();
                    }
                    CallTargetKind::SelfCall => {
                        let off = self.sink.len();
                        self.sink.load_imm32_patchable(Gpr::T9, 0);
                        self.relocs.push(MipsReloc {
                            offset: off,
                            kind: MipsRelocKind::SelfAddr32,
                        });
                        self.sink.jalr(Gpr::T9);
                        self.sink.nop();
                    }
                    CallTargetKind::Indirect => {
                        // Indirect target is the last `reg_use` before any fixed defs (`$v0`/`$v1`).
                        let ops = self.vcode.inst_op_ranges[inst.index()];
                        let op_slice = &self.vcode.operands
                            [ops.0 as usize..ops.0 as usize + usize::from(ops.1)];
                        let target_idx = op_slice
                            .iter()
                            .enumerate()
                            .rev()
                            .find_map(|(idx, op)| {
                                (op.kind() == regalloc2::OperandKind::Use
                                    && op.constraint() == regalloc2::OperandConstraint::Reg)
                                    .then_some(idx)
                            })
                            .ok_or_else(|| {
                                InternalError(
                                    "mips backend: indirect call missing target operand".into(),
                                )
                            })?;
                        let fn_gpr = alloc_gpr(allocs[target_idx]);
                        // SVR4 MIPS O32 PIC ABI requires `$t9` (`$25`) to hold the callee address.
                        self.sink.mov(Gpr::T9, fn_gpr);
                        self.sink.jalr(Gpr::T9);
                        self.sink.nop();
                    }
                }
                self.sched_run_start = self.sink.len();
            }

            MipsInst::Jump { target } => {
                self.emit_jump(*target, next_block);
            }

            MipsInst::BranchNz {
                true_target,
                false_target,
            } => {
                let cond = alloc_gpr(allocs[0]);
                if next_block == Some(*true_target) {
                    // `beq cond, $zero, false_target` -> fall through to `true_target`
                    let w = (0x04u32 << 26) | (u32::from(cond.hw()) << 21);
                    self.emit_cond_branch_word(w, *false_target);
                } else {
                    let w = (0x05u32 << 26) | (u32::from(cond.hw()) << 21);
                    self.emit_cond_branch_word(w, *true_target);
                    self.emit_jump(*false_target, next_block);
                }
            }

            MipsInst::BranchCmp32 {
                kind,
                true_target,
                false_target,
            } => {
                let lhs = alloc_gpr(allocs[0]);
                let rhs = alloc_gpr(allocs[1]);
                let (eff_kind, taken, fall) = if next_block == Some(*true_target) {
                    (kind.invert(), *false_target, *true_target)
                } else {
                    (*kind, *true_target, *false_target)
                };
                match eff_kind {
                    IntCmpKind::Eq => {
                        let w = (0x04u32 << 26)
                            | (u32::from(lhs.hw()) << 21)
                            | (u32::from(rhs.hw()) << 16);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Ne => {
                        let w = (0x05u32 << 26)
                            | (u32::from(lhs.hw()) << 21)
                            | (u32::from(rhs.hw()) << 16);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Slt => {
                        self.sink.slt(Gpr::AT, lhs, rhs);
                        let w = (0x05u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Ult => {
                        self.sink.sltu(Gpr::AT, lhs, rhs);
                        let w = (0x05u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Sgt => {
                        self.sink.slt(Gpr::AT, rhs, lhs);
                        let w = (0x05u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Ugt => {
                        self.sink.sltu(Gpr::AT, rhs, lhs);
                        let w = (0x05u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Sle => {
                        self.sink.slt(Gpr::AT, rhs, lhs);
                        let w = (0x04u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Ule => {
                        self.sink.sltu(Gpr::AT, rhs, lhs);
                        let w = (0x04u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Sge => {
                        self.sink.slt(Gpr::AT, lhs, rhs);
                        let w = (0x04u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                    IntCmpKind::Uge => {
                        self.sink.sltu(Gpr::AT, lhs, rhs);
                        let w = (0x04u32 << 26) | (u32::from(Gpr::AT.hw()) << 21);
                        self.emit_cond_branch_word(w, taken);
                    }
                }
                self.emit_jump(fall, next_block);
            }

            MipsInst::JumpTable {
                default_target,
                targets,
            } => {
                self.flush_sched_run();
                let idx = alloc_gpr(allocs[0]);
                let num_targets = targets.len() as u32;
                // Bounds check: `if idx >=u num_targets -> default_target`
                self.sink.load_imm32(Gpr::AT, num_targets);
                self.sink.sltu(Gpr::AT, idx, Gpr::AT);
                self.pad_for_r5900_short_loop(*default_target);
                let br_def_off = self.sink.len();
                self.sink.beq(Gpr::AT, Gpr::ZERO, 0);
                self.sink.sll(Gpr::T8, idx, 2); // delay slot: `t8 = idx * 4`
                self.branch_fixups.push(BranchFixup {
                    offset: br_def_off,
                    target: *default_target,
                    is_conditional: true,
                });

                // PC-relative jump table lookup into trailing data pool (after `code_len`):
                // `bal +1` sets `$ra = pc_base`.
                self.sink.bal(1);
                self.sink.nop();
                let pc_base_offset = self.sink.len();
                let lui_ori_offset = self.sink.len();
                self.sink.load_imm32_patchable(Gpr::AT, 0); // patched to `(table_off - pc_base)`
                self.sink.addu(Gpr::AT, Gpr::AT, Gpr::T8);
                self.sink.addu(Gpr::AT, Gpr::RA, Gpr::AT);
                self.sink.lw(Gpr::AT, 0, Gpr::AT);
                self.sink.addu(Gpr::AT, Gpr::RA, Gpr::AT);
                self.sink.jr(Gpr::AT);
                self.sink.nop();
                self.jump_table_fixups.push(JumpTableFixup {
                    pc_base_offset,
                    lui_ori_offset,
                    targets: targets.clone(),
                });
                self.sched_run_start = self.sink.len();
            }

            MipsInst::Ret => {
                self.emit_epilogue_and_ret();
            }

            MipsInst::CondTrap { trap_if_zero } => {
                let cond = alloc_gpr(allocs[0]);
                self.flush_sched_run();
                if *trap_if_zero {
                    self.sink.teq(cond, Gpr::ZERO);
                } else {
                    self.sink.tne(cond, Gpr::ZERO);
                }
                self.sched_run_start = self.sink.len();
            }

            MipsInst::DebugTrap | MipsInst::Trap => {
                self.flush_sched_run();
                self.sink.teq_zero();
                self.sched_run_start = self.sink.len();
            }
        }
        Ok(())
    }

    /// Emits variable-amount 64-bit shifts/rotates (`sh & 63`) using `$at` and `$t8` safely even
    /// when `dl`/`dh` alias `al`/`ah`/`sh`.
    fn emit_shift64_var(&mut self, kind: Shift64Kind, dl: Gpr, dh: Gpr, al: Gpr, ah: Gpr, sh: Gpr) {
        // Save inputs safely onto scratch stack or copy? We only have 2 scratch regs (`$at`, `$t8`),
        // AND `al`/`ah`/`sh` could overlap `dl`/`dh`! Look closely:
        // If we spill `al`/`ah`/`sh`? No need if we use `$t9` (`regalloc2` scratch, dead during
        // instruction body!) as scratch #3!
        // `regalloc2` guarantees `scratch_by_class[0]` (`$t9`) is NEVER allocated to any operand!
        // Verify: `$t9` is strictly free inside `emit_inst`!
        let s_lo = Gpr::AT;
        let s_hi = Gpr::T8;
        let s_sh = Gpr::T9;

        self.sink.mov(s_lo, al);
        self.sink.mov(s_hi, ah);
        self.sink.andi(s_sh, sh, 63);

        // Zero shift fast exit: if `s_sh == 0` -> done
        let br_zero = self.sink.len();
        self.sink.beq(s_sh, Gpr::ZERO, 0);
        self.sink.nop();

        // Check `s_sh >= 32` (`andi dl_tmp, s_sh, 32` — use `sltiu` into `dl`? Safe since `s_lo`/`s_hi`/`s_sh` hold all inputs!)
        self.sink.andi(dl, s_sh, 32);
        let br_ge32 = self.sink.len();
        self.sink.bne(dl, Gpr::ZERO, 0);
        self.sink.nop();

        // ---- Case 1: 1 <= s_sh <= 31 ----
        // `inv = 32 - s_sh` stored in `dh` temporarily.
        self.sink.addiu(dh, Gpr::ZERO, 32);
        self.sink.subu(dh, dh, s_sh);
        match kind {
            Shift64Kind::Shl => {
                self.sink.sllv(dl, s_hi, s_sh);
                self.sink.srlv(dh, s_lo, dh);
                self.sink.or(dh, dl, dh);
                self.sink.sllv(dl, s_lo, s_sh);
            }
            Shift64Kind::Ushr => {
                self.sink.srlv(dl, s_lo, s_sh);
                self.sink.sllv(dh, s_hi, dh);
                self.sink.or(dl, dl, dh);
                self.sink.srlv(dh, s_hi, s_sh);
            }
            Shift64Kind::Sshr => {
                self.sink.srlv(dl, s_lo, s_sh);
                self.sink.sllv(dh, s_hi, dh);
                self.sink.or(dl, dl, dh);
                self.sink.srav(dh, s_hi, s_sh);
            }
            Shift64Kind::Rotl => {
                // `new_lo = (s_lo << s_sh) | (s_hi >>u inv)`
                // `new_hi = (s_hi << s_sh) | (s_lo >>u inv)`
                self.sink.sllv(dl, s_lo, s_sh);
                self.sink.srlv(s_lo, s_lo, dh); // `s_lo` now holds `old_lo >>u inv`
                self.sink.srlv(dh, s_hi, dh); // `dh` now holds `old_hi >>u inv`
                self.sink.or(dl, dl, dh); // `dl = new_lo`
                self.sink.sllv(dh, s_hi, s_sh);
                self.sink.or(dh, dh, s_lo); // `dh = new_hi`
            }
            Shift64Kind::Rotr => {
                // `new_lo = (s_lo >>u s_sh) | (s_hi << inv)`
                // `new_hi = (s_hi >>u s_sh) | (s_lo << inv)`
                self.sink.srlv(dl, s_lo, s_sh);
                self.sink.sllv(s_lo, s_lo, dh);
                self.sink.sllv(dh, s_hi, dh);
                self.sink.or(dl, dl, dh);
                self.sink.srlv(dh, s_hi, s_sh);
                self.sink.or(dh, dh, s_lo);
            }
        }
        let br_done1 = self.sink.len();
        self.sink.b(0);
        self.sink.nop();

        // ---- Case 2: 32 <= s_sh <= 63 ----
        let ge32_off = self.sink.len();
        self.sink.patch_branch16(br_ge32, ge32_off);
        self.sink.andi(s_sh, s_sh, 31);
        match kind {
            Shift64Kind::Shl => {
                self.sink.sllv(dh, s_lo, s_sh);
                self.sink.mov(dl, Gpr::ZERO);
            }
            Shift64Kind::Ushr => {
                self.sink.srlv(dl, s_hi, s_sh);
                self.sink.mov(dh, Gpr::ZERO);
            }
            Shift64Kind::Sshr => {
                self.sink.srav(dl, s_hi, s_sh);
                self.sink.sra(dh, s_hi, 31);
            }
            Shift64Kind::Rotl => {
                let br_exact32 = self.sink.len();
                self.sink.beq(s_sh, Gpr::ZERO, 0);
                self.sink.nop();
                self.sink.addiu(dh, Gpr::ZERO, 32);
                self.sink.subu(dh, dh, s_sh);
                // Swap `s_lo`/`s_hi` roles then rotate left by `s_sh`:
                self.sink.sllv(dl, s_hi, s_sh);
                self.sink.srlv(s_hi, s_hi, dh);
                self.sink.srlv(dh, s_lo, dh);
                self.sink.or(dl, dl, dh);
                self.sink.sllv(dh, s_lo, s_sh);
                self.sink.or(dh, dh, s_hi);
                let br_done2 = self.sink.len();
                self.sink.b(0);
                self.sink.nop();
                let exact32_off = self.sink.len();
                self.sink.patch_branch16(br_exact32, exact32_off);
                self.sink.mov(dl, s_hi);
                self.sink.mov(dh, s_lo);
                let after2 = self.sink.len();
                self.sink.patch_branch16(br_done2, after2);
            }
            Shift64Kind::Rotr => {
                let br_exact32 = self.sink.len();
                self.sink.beq(s_sh, Gpr::ZERO, 0);
                self.sink.nop();
                self.sink.addiu(dh, Gpr::ZERO, 32);
                self.sink.subu(dh, dh, s_sh);
                self.sink.srlv(dl, s_hi, s_sh);
                self.sink.sllv(s_hi, s_hi, dh);
                self.sink.sllv(dh, s_lo, dh);
                self.sink.or(dl, dl, dh);
                self.sink.srlv(dh, s_lo, s_sh);
                self.sink.or(dh, dh, s_hi);
                let br_done2 = self.sink.len();
                self.sink.b(0);
                self.sink.nop();
                let exact32_off = self.sink.len();
                self.sink.patch_branch16(br_exact32, exact32_off);
                self.sink.mov(dl, s_hi);
                self.sink.mov(dh, s_lo);
                let after2 = self.sink.len();
                self.sink.patch_branch16(br_done2, after2);
            }
        }
        let br_done_end = self.sink.len();
        self.sink.b(0);
        self.sink.nop();

        // ---- Case 0: s_sh == 0 ----
        let zero_off = self.sink.len();
        self.sink.patch_branch16(br_zero, zero_off);
        self.sink.mov(dl, s_lo);
        self.sink.mov(dh, s_hi);

        let end_off = self.sink.len();
        self.sink.patch_branch16(br_done1, end_off);
        self.sink.patch_branch16(br_done_end, end_off);
    }

    /// Emits a MIPS II/III `ll`/`sc` CAS loop padded to >= 6 instructions (R5900 short-loop safe).
    fn emit_atomic_cas32(&mut self, bytes: u8, dst: Gpr, addr: Gpr, exp: Gpr, new_v: Gpr) {
        if bytes == 4 {
            self.sink.sync();
            let loop_off = self.sink.len();
            self.sink.ll(Gpr::T8, 0, addr);
            let br_fail = self.sink.len();
            self.sink.bne(Gpr::T8, exp, 0);
            self.sink.nop();
            self.sink.mov(Gpr::AT, new_v);
            self.sink.sc(Gpr::AT, 0, addr);
            // Ensure >= 6 instructions before backward conditional branch (R5900 short-loop safe!)
            while self.sink.len().saturating_sub(loop_off) < 24 {
                self.sink.nop();
            }
            let br_retry = self.sink.len();
            self.sink.beq(Gpr::AT, Gpr::ZERO, 0);
            self.sink.nop();
            self.sink.patch_branch16(br_retry, loop_off);
            let done_off = self.sink.len();
            self.sink.patch_branch16(br_fail, done_off);
            self.sink.sync();
            self.sink.mov(dst, Gpr::T8);
            return;
        }

        // Sub-word (1 or 2 bytes) aligned word CAS using `$t9` (`regalloc2` scratch) + `$at` + `$t8`.
        // Mask width: 0xFF (bytes==1) or 0xFFFF (bytes==2).
        let mask_imm = if bytes == 1 { 0x00FFu16 } else { 0xFFFFu16 };
        self.sink.sync();
        let loop_off = self.sink.len();
        self.sink.addiu(Gpr::T9, Gpr::ZERO, -4);
        self.sink.and(Gpr::T9, addr, Gpr::T9); // `$t9 = addr & !3`
        self.sink.ll(Gpr::T8, 0, Gpr::T9); // `$t8 = full word`
        self.sink.andi(Gpr::AT, addr, 3);
        self.sink.sll(Gpr::AT, Gpr::AT, 3); // `$at = bit_shift`
        self.sink.srlv(Gpr::T9, Gpr::T8, Gpr::AT);
        self.sink.andi(Gpr::T9, Gpr::T9, mask_imm); // `$t9 = extracted old subword`
        self.sink.xor(Gpr::AT, Gpr::T9, exp);
        self.sink.andi(Gpr::AT, Gpr::AT, mask_imm);
        let br_fail = self.sink.len();
        self.sink.bne(Gpr::AT, Gpr::ZERO, 0);
        self.sink.nop();
        self.sink.andi(Gpr::AT, addr, 3);
        self.sink.sll(Gpr::AT, Gpr::AT, 3); // `$at = shift`
        self.sink.ori(Gpr::T9, Gpr::ZERO, mask_imm);
        self.sink.sllv(Gpr::T9, Gpr::T9, Gpr::AT); // `$t9 = shifted mask`
        self.sink.nor(Gpr::T9, Gpr::T9, Gpr::ZERO); // `$t9 = ~shifted_mask`
        self.sink.and(Gpr::T8, Gpr::T8, Gpr::T9); // clear field in `$t8`
        self.sink.andi(Gpr::T9, new_v, mask_imm);
        self.sink.sllv(Gpr::T9, Gpr::T9, Gpr::AT); // shifted new_v
        self.sink.or(Gpr::T8, Gpr::T8, Gpr::T9); // `$t8 = updated word`
        self.sink.addiu(Gpr::T9, Gpr::ZERO, -4);
        self.sink.and(Gpr::T9, addr, Gpr::T9); // `$t9 = addr & !3`
        self.sink.sc(Gpr::T8, 0, Gpr::T9);
        let br_retry = self.sink.len();
        self.sink.beq(Gpr::T8, Gpr::ZERO, 0);
        self.sink.nop();
        self.sink.patch_branch16(br_retry, loop_off);
        self.sink.andi(Gpr::T9, exp, mask_imm);
        let done_off = self.sink.len();
        self.sink.patch_branch16(br_fail, done_off);
        self.sink.sync();
        self.sink.mov(dst, Gpr::T9);
    }

    /// Emits a MIPS II/III `ll`/`sc` RMW loop padded to >= 6 instructions (R5900 short-loop safe),
    /// with zero memory accesses between `ll` and `sc`.
    fn emit_atomic_rmw32(
        &mut self,
        op: AtomicRmwKind,
        bytes: u8,
        dst: Gpr,
        addr: Gpr,
        val: Gpr,
        subword_tmps: Option<(Gpr, Gpr)>,
    ) -> Result<()> {
        if bytes == 4 {
            self.sink.sync();
            let loop_off = self.sink.len();
            self.sink.ll(Gpr::T8, 0, addr);
            match op {
                AtomicRmwKind::Xchg => self.sink.mov(Gpr::AT, val),
                AtomicRmwKind::Add => self.sink.addu(Gpr::AT, Gpr::T8, val),
                AtomicRmwKind::Sub => self.sink.subu(Gpr::AT, Gpr::T8, val),
                AtomicRmwKind::And => self.sink.and(Gpr::AT, Gpr::T8, val),
                AtomicRmwKind::Or => self.sink.or(Gpr::AT, Gpr::T8, val),
                AtomicRmwKind::Xor => self.sink.xor(Gpr::AT, Gpr::T8, val),
            }
            self.sink.sc(Gpr::AT, 0, addr);
            while self.sink.len().saturating_sub(loop_off) < 24 {
                self.sink.nop();
            }
            let br_retry = self.sink.len();
            self.sink.beq(Gpr::AT, Gpr::ZERO, 0);
            self.sink.nop();
            self.sink.patch_branch16(br_retry, loop_off);
            self.sink.sync();
            self.sink.mov(dst, Gpr::T8);
            return Ok(());
        }

        // Sub-word (1 or 2 bytes) RMW on aligned 32-bit word using register-only temporaries
        // (`tmp_old`, `tmp_new`, `$t8`, `$t9`, `$at`) so zero loads/stores occur between `ll`/`sc`.
        let Some((tmp_old, tmp_new)) = subword_tmps else {
            return Err(InternalError(
                "sub-word AtomicRmw32 missing scratch registers".into(),
            ));
        };
        let mask_imm = if bytes == 1 { 0x00FFu16 } else { 0xFFFFu16 };
        self.sink.sync();
        let loop_off = self.sink.len();
        self.sink.addiu(Gpr::T9, Gpr::ZERO, -4);
        self.sink.and(Gpr::T9, addr, Gpr::T9);
        self.sink.ll(Gpr::T8, 0, Gpr::T9);
        self.sink.andi(Gpr::AT, addr, 3);
        self.sink.sll(Gpr::AT, Gpr::AT, 3);
        self.sink.srlv(tmp_old, Gpr::T8, Gpr::AT);
        self.sink.andi(tmp_old, tmp_old, mask_imm);
        match op {
            AtomicRmwKind::Xchg => self.sink.andi(tmp_new, val, mask_imm),
            AtomicRmwKind::Add => {
                self.sink.addu(tmp_new, tmp_old, val);
                self.sink.andi(tmp_new, tmp_new, mask_imm);
            }
            AtomicRmwKind::Sub => {
                self.sink.subu(tmp_new, tmp_old, val);
                self.sink.andi(tmp_new, tmp_new, mask_imm);
            }
            AtomicRmwKind::And => {
                self.sink.and(tmp_new, tmp_old, val);
                self.sink.andi(tmp_new, tmp_new, mask_imm);
            }
            AtomicRmwKind::Or => {
                self.sink.or(tmp_new, tmp_old, val);
                self.sink.andi(tmp_new, tmp_new, mask_imm);
            }
            AtomicRmwKind::Xor => {
                self.sink.xor(tmp_new, tmp_old, val);
                self.sink.andi(tmp_new, tmp_new, mask_imm);
            }
        }
        self.sink.sllv(tmp_new, tmp_new, Gpr::AT);
        self.sink.ori(Gpr::T9, Gpr::ZERO, mask_imm);
        self.sink.sllv(Gpr::T9, Gpr::T9, Gpr::AT);
        self.sink.nor(Gpr::T9, Gpr::T9, Gpr::ZERO);
        self.sink.and(Gpr::T8, Gpr::T8, Gpr::T9);
        self.sink.or(Gpr::T8, Gpr::T8, tmp_new);
        self.sink.addiu(Gpr::T9, Gpr::ZERO, -4);
        self.sink.and(Gpr::T9, addr, Gpr::T9);
        self.sink.sc(Gpr::T8, 0, Gpr::T9);
        let br_retry = self.sink.len();
        self.sink.beq(Gpr::T8, Gpr::ZERO, 0);
        self.sink.nop();
        self.sink.patch_branch16(br_retry, loop_off);
        self.sink.sync();
        self.sink.mov(dst, tmp_old);
        Ok(())
    }

    fn emit_all(mut self) -> Result<CompiledMipsCode> {
        let n_blocks = self.vcode.blocks.len();
        // Hot-first, cold-tail block layout (entry block 0 always first!) so hot JPC loops stay
        // compact inside PS2 R5900's 16 KiB L1I cache.
        let mut order = Vec::with_capacity(n_blocks);
        order.push(Block::new(0));
        for (b, info) in self.vcode.blocks.iter().enumerate().skip(1) {
            if !info.is_cold {
                order.push(Block::new(b));
            }
        }
        for (b, info) in self.vcode.blocks.iter().enumerate().skip(1) {
            if info.is_cold {
                order.push(Block::new(b));
            }
        }

        // Emit the function prologue at byte offset 0 (the callable entry point targeted by
        // `MipsRelocKind::SelfAddr32`) BEFORE recording `block_offsets[0]` so any intra-function
        // branch targeting `Block(0)` lands strictly after stack allocation and callee-saved saves.
        self.emit_prologue();

        for (pos, &block) in order.iter().enumerate() {
            let next_block = order.get(pos + 1).copied();
            self.block_offsets[block.index()] = self.sink.len();
            self.block_emitted[block.index()] = true;
            self.sched_run_start = self.sink.len();

            // Emit all regalloc2 edits and instructions in exact scheduled order for `block`.
            let items: Vec<InstOrEdit<'_>> = self
                .output
                .block_insts_and_edits(self.vcode, block)
                .collect();
            for item in items {
                match item {
                    InstOrEdit::Edit(edit) => self.emit_edit(edit),
                    InstOrEdit::Inst(inst) => {
                        let allocs = self.output.inst_allocs(inst);
                        self.emit_inst(inst, allocs, next_block)?;
                    }
                }
            }
            self.flush_sched_run();
        }

        // Patch all intra-function 16-bit branches.
        for fix in &self.branch_fixups {
            let target_off = self.block_offsets[fix.target.index()];
            if !self.sink.patch_branch16(fix.offset, target_off) {
                return Err(InternalError(format!(
                    "MIPS32 branch out of ±128 KiB range (offset={}, target={}, cond={})",
                    fix.offset, target_off, fix.is_conditional
                )));
            }
        }

        let code_len = self.sink.len();

        // Emit trailing PC-relative jump tables (strictly after `code_len`, out of L1I!).
        if !self.jump_table_fixups.is_empty() {
            self.sink.align_to(4);
            let fixups = std::mem::take(&mut self.jump_table_fixups);
            for jt in fixups {
                let table_off = self.sink.len();
                let rel_table = (table_off as isize - jt.pc_base_offset as isize) as i32 as u32;
                self.sink
                    .patch_imm32_in_place(jt.lui_ori_offset, Gpr::AT, rel_table);
                for t_blk in jt.targets {
                    let target_off = self.block_offsets[t_blk.index()];
                    let rel_target = (target_off as isize - jt.pc_base_offset as isize) as i32;
                    self.sink.emit_u32(rel_target as u32);
                }
            }
        }

        let code = self.sink.into_bytes();
        let ee_stats = analyze_ee_machine_code(&code, code_len);
        if ee_stats.illegal_insns > 0 {
            return Err(InternalError(format!(
                "MIPS32 backend emitted {} non-R5900-legal instruction words",
                ee_stats.illegal_insns
            )));
        }
        if ee_stats.short_loop_hazards > 0 {
            return Err(InternalError(format!(
                "MIPS32 backend emitted {} unpadded R5900 short-loop branches",
                ee_stats.short_loop_hazards
            )));
        }

        Ok(CompiledMipsCode {
            code,
            code_len,
            alignment: 16,
            relocs: self.relocs,
            ee_stats,
        })
    }
}

/// Emits physical MIPS32 O32 LE machine code from register-allocated [`MipsVCode`].
///
/// # Errors
/// Returns an error if branch range or instruction legality validation fails.
pub(crate) fn emit_vcode_to_mips(vcode: &MipsVCode, output: &Output) -> Result<CompiledMipsCode> {
    let emitter = Emitter::new(vcode, output);
    emitter.emit_all()
}
