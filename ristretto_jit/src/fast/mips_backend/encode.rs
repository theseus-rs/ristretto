//! Strict MIPS II/III O32 little-endian (`PlayStation` 2 R5900 compatible) instruction encoder.
//!
//! Emits strictly R5900-legal 32-bit little-endian integer instructions (MIPS I/II/III, `MOVZ`/`MOVN`,
//! and `LL`/`SC` emulated by `frno7/linux` on R5900). Strictly forbids MIPS32 `SPECIAL2` (`0x1C` =
//! R5900 MMI), `SPECIAL3` (`0x1F` = R5900 `SQ`), `MIPS32r2` `ROTR`, and all COP1/FPU instructions.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    reason = "MIPS instruction encoder packs validated 5-bit register numbers and 16-bit immediates"
)]

use super::regs::Gpr;

/// Little-endian MIPS32 instruction buffer with relocatable branch & 32-bit address patching.
#[derive(Clone, Debug, Default)]
pub(crate) struct CodeSink {
    bytes: Vec<u8>,
}

impl CodeSink {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(512),
        }
    }

    #[inline]
    pub(crate) const fn len(&self) -> usize {
        self.bytes.len()
    }

    #[inline]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    #[inline]
    pub(crate) fn emit_u32(&mut self, word: u32) {
        self.bytes.extend_from_slice(&word.to_le_bytes());
    }

    #[inline]
    pub(crate) fn emit_bytes(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
    }

    pub(crate) fn align_to(&mut self, align: usize) {
        let mask = align - 1;
        while (self.bytes.len() & mask) != 0 {
            self.bytes.push(0);
        }
    }

    #[inline]
    pub(crate) fn read_u32(&self, offset: usize) -> u32 {
        u32::from_le_bytes([
            self.bytes[offset],
            self.bytes[offset + 1],
            self.bytes[offset + 2],
            self.bytes[offset + 3],
        ])
    }

    #[inline]
    pub(crate) fn patch_u32(&mut self, offset: usize, word: u32) {
        self.bytes[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    }

    /// Patches the 16-bit signed word displacement of a MIPS I-type/REGIMM branch at `offset`
    /// targeting `target_byte_off` (`disp = (target - (offset + 4)) >> 2`).
    pub(crate) fn patch_branch16(&mut self, offset: usize, target_byte_off: usize) -> bool {
        let pc_plus_4 = offset as isize + 4;
        let delta_bytes = target_byte_off as isize - pc_plus_4;
        if (delta_bytes & 3) != 0 {
            return false;
        }
        let delta_words = delta_bytes >> 2;
        if !(-32768..=32767).contains(&delta_words) {
            return false;
        }
        let old = self.read_u32(offset);
        let patched = (old & 0xFFFF_0000) | u32::from(delta_words as i16 as u16);
        self.patch_u32(offset, patched);
        true
    }

    /// Emits a fixed 2-instruction patchable `lui dst, hi; ori dst, dst, lo` 32-bit immediate load
    /// (8 bytes) so `SharedJitArena` can patch runtime helper addresses in place.
    pub(crate) fn load_imm32_patchable(&mut self, dst: Gpr, val: u32) {
        let hi = (val >> 16) as u16;
        let lo = (val & 0xFFFF) as u16;
        self.lui(dst, hi);
        self.ori(dst, dst, lo);
    }

    /// Patches a 2-instruction `lui`/`ori` sequence previously emitted by [`Self::load_imm32_patchable`].
    pub(crate) fn patch_imm32_at(buf: &mut [u8], offset: usize, dst: Gpr, val: u32) {
        let hi = (val >> 16) as u16;
        let lo = (val & 0xFFFF) as u16;
        let w0 = enc_i(0x0F, Gpr::ZERO, dst, hi);
        let w1 = enc_i(0x0D, dst, dst, lo);
        buf[offset..offset + 4].copy_from_slice(&w0.to_le_bytes());
        buf[offset + 4..offset + 8].copy_from_slice(&w1.to_le_bytes());
    }

    /// Patches a 2-instruction `lui`/`ori` sequence in place inside this sink.
    #[inline]
    pub(crate) fn patch_imm32_in_place(&mut self, offset: usize, dst: Gpr, val: u32) {
        Self::patch_imm32_at(&mut self.bytes, offset, dst, val);
    }

    /// Materializes an arbitrary 32-bit constant into `dst` in 1 or 2 instructions.
    pub(crate) fn load_imm32(&mut self, dst: Gpr, val: u32) {
        let signed = val as i32;
        if (-32768..=32767).contains(&signed) {
            self.addiu(dst, Gpr::ZERO, signed as i16);
        } else if (val & 0xFFFF_0000) == 0 {
            self.ori(dst, Gpr::ZERO, val as u16);
        } else if val.trailing_zeros() >= 16 {
            self.lui(dst, (val >> 16) as u16);
        } else {
            self.lui(dst, (val >> 16) as u16);
            self.ori(dst, dst, (val & 0xFFFF) as u16);
        }
    }

    // ---- Core R-type instructions ----
    #[inline]
    pub(crate) fn nop(&mut self) {
        self.emit_u32(0);
    }
    #[inline]
    pub(crate) fn sll(&mut self, rd: Gpr, rt: Gpr, sa: u8) {
        self.emit_u32(enc_r(Gpr::ZERO, rt, rd, sa & 31, 0x00));
    }
    #[inline]
    pub(crate) fn srl(&mut self, rd: Gpr, rt: Gpr, sa: u8) {
        self.emit_u32(enc_r(Gpr::ZERO, rt, rd, sa & 31, 0x02));
    }
    #[inline]
    pub(crate) fn sra(&mut self, rd: Gpr, rt: Gpr, sa: u8) {
        self.emit_u32(enc_r(Gpr::ZERO, rt, rd, sa & 31, 0x03));
    }
    #[inline]
    pub(crate) fn sllv(&mut self, rd: Gpr, rt: Gpr, rs: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x04));
    }
    #[inline]
    pub(crate) fn srlv(&mut self, rd: Gpr, rt: Gpr, rs: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x06));
    }
    #[inline]
    pub(crate) fn srav(&mut self, rd: Gpr, rt: Gpr, rs: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x07));
    }
    #[inline]
    pub(crate) fn jr(&mut self, rs: Gpr) {
        self.emit_u32(enc_r(rs, Gpr::ZERO, Gpr::ZERO, 0, 0x08));
    }
    #[inline]
    pub(crate) fn jalr(&mut self, rs: Gpr) {
        self.emit_u32(enc_r(rs, Gpr::ZERO, Gpr::RA, 0, 0x09));
    }
    #[inline]
    pub(crate) fn movz(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x0A));
    }
    #[inline]
    pub(crate) fn movn(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x0B));
    }
    #[inline]
    pub(crate) fn sync(&mut self) {
        self.emit_u32(0x0000_000F);
    }
    #[inline]
    pub(crate) fn mfhi(&mut self, rd: Gpr) {
        self.emit_u32(enc_r(Gpr::ZERO, Gpr::ZERO, rd, 0, 0x10));
    }
    #[inline]
    pub(crate) fn mflo(&mut self, rd: Gpr) {
        self.emit_u32(enc_r(Gpr::ZERO, Gpr::ZERO, rd, 0, 0x12));
    }
    #[inline]
    pub(crate) fn mult(&mut self, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, Gpr::ZERO, 0, 0x18));
    }
    #[inline]
    pub(crate) fn multu(&mut self, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, Gpr::ZERO, 0, 0x19));
    }
    #[inline]
    pub(crate) fn div(&mut self, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, Gpr::ZERO, 0, 0x1A));
    }
    #[inline]
    pub(crate) fn divu(&mut self, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, Gpr::ZERO, 0, 0x1B));
    }
    #[inline]
    pub(crate) fn addu(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x21));
    }
    #[inline]
    pub(crate) fn subu(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x23));
    }
    #[inline]
    pub(crate) fn and(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x24));
    }
    #[inline]
    pub(crate) fn or(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x25));
    }
    #[inline]
    pub(crate) fn xor(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x26));
    }
    #[inline]
    pub(crate) fn nor(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x27));
    }
    #[inline]
    pub(crate) fn slt(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x2A));
    }
    #[inline]
    pub(crate) fn sltu(&mut self, rd: Gpr, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, rd, 0, 0x2B));
    }
    #[inline]
    pub(crate) fn teq(&mut self, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, Gpr::ZERO, 0, 0x34));
    }
    #[inline]
    pub(crate) fn tne(&mut self, rs: Gpr, rt: Gpr) {
        self.emit_u32(enc_r(rs, rt, Gpr::ZERO, 0, 0x36));
    }
    #[inline]
    pub(crate) fn teq_zero(&mut self) {
        // `teq $0, $0` (MIPS II/III trap; raises SIGTRAP)
        self.teq(Gpr::ZERO, Gpr::ZERO);
    }
    #[inline]
    pub(crate) fn mov(&mut self, dst: Gpr, src: Gpr) {
        if dst != src {
            self.addu(dst, src, Gpr::ZERO);
        }
    }

    // ---- I-type arithmetic / logic ----
    #[inline]
    pub(crate) fn addiu(&mut self, rt: Gpr, rs: Gpr, imm: i16) {
        self.emit_u32(enc_i(0x09, rs, rt, imm as u16));
    }
    #[inline]
    pub(crate) fn slti(&mut self, rt: Gpr, rs: Gpr, imm: i16) {
        self.emit_u32(enc_i(0x0A, rs, rt, imm as u16));
    }
    #[inline]
    pub(crate) fn sltiu(&mut self, rt: Gpr, rs: Gpr, imm: i16) {
        self.emit_u32(enc_i(0x0B, rs, rt, imm as u16));
    }
    #[inline]
    pub(crate) fn andi(&mut self, rt: Gpr, rs: Gpr, imm: u16) {
        self.emit_u32(enc_i(0x0C, rs, rt, imm));
    }
    #[inline]
    pub(crate) fn ori(&mut self, rt: Gpr, rs: Gpr, imm: u16) {
        self.emit_u32(enc_i(0x0D, rs, rt, imm));
    }
    #[inline]
    pub(crate) fn xori(&mut self, rt: Gpr, rs: Gpr, imm: u16) {
        self.emit_u32(enc_i(0x0E, rs, rt, imm));
    }
    #[inline]
    pub(crate) fn lui(&mut self, rt: Gpr, imm: u16) {
        self.emit_u32(enc_i(0x0F, Gpr::ZERO, rt, imm));
    }

    // ---- Branches (PC-relative 16-bit signed word displacement) ----
    #[inline]
    pub(crate) fn b(&mut self, disp_words: i16) {
        self.beq(Gpr::ZERO, Gpr::ZERO, disp_words);
    }
    #[inline]
    pub(crate) fn beq(&mut self, rs: Gpr, rt: Gpr, disp_words: i16) {
        self.emit_u32(enc_i(0x04, rs, rt, disp_words as u16));
    }
    #[inline]
    pub(crate) fn bne(&mut self, rs: Gpr, rt: Gpr, disp_words: i16) {
        self.emit_u32(enc_i(0x05, rs, rt, disp_words as u16));
    }
    #[inline]
    pub(crate) fn blez(&mut self, rs: Gpr, disp_words: i16) {
        self.emit_u32(enc_i(0x06, rs, Gpr::ZERO, disp_words as u16));
    }
    #[inline]
    pub(crate) fn bgtz(&mut self, rs: Gpr, disp_words: i16) {
        self.emit_u32(enc_i(0x07, rs, Gpr::ZERO, disp_words as u16));
    }
    #[inline]
    pub(crate) fn bltz(&mut self, rs: Gpr, disp_words: i16) {
        self.emit_u32(enc_i(0x01, rs, Gpr(0x00), disp_words as u16));
    }
    #[inline]
    pub(crate) fn bgez(&mut self, rs: Gpr, disp_words: i16) {
        self.emit_u32(enc_i(0x01, rs, Gpr(0x01), disp_words as u16));
    }
    /// `bgezal $zero, disp` (`bal`): links `PC + 8` into `$ra` without touching any GPR.
    #[inline]
    pub(crate) fn bal(&mut self, disp_words: i16) {
        self.emit_u32(enc_i(0x01, Gpr::ZERO, Gpr(0x11), disp_words as u16));
    }

    // ---- Loads / Stores / Atomics ----
    #[inline]
    pub(crate) fn lb(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x20, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn lh(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x21, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn lwl(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x22, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn lw(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x23, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn lbu(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x24, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn lhu(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x25, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn lwr(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x26, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn sb(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x28, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn sh(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x29, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn swl(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x2A, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn sw(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x2B, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn swr(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x2E, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn ll(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x30, base, rt, off as u16));
    }
    #[inline]
    pub(crate) fn sc(&mut self, rt: Gpr, off: i16, base: Gpr) {
        self.emit_u32(enc_i(0x38, base, rt, off as u16));
    }
}

#[inline]
const fn enc_r(rs: Gpr, rt: Gpr, rd: Gpr, shamt: u8, funct: u8) -> u32 {
    ((rs.hw() as u32) << 21)
        | ((rt.hw() as u32) << 16)
        | ((rd.hw() as u32) << 11)
        | (((shamt & 31) as u32) << 6)
        | ((funct & 63) as u32)
}

#[inline]
const fn enc_i(op: u8, rs: Gpr, rt: Gpr, imm: u16) -> u32 {
    ((op as u32) << 26) | ((rs.hw() as u32) << 21) | ((rt.hw() as u32) << 16) | (imm as u32)
}

/// Validates that a 32-bit MIPS instruction word is strictly legal on `PlayStation` 2's R5900
/// Emotion Engine (under `frno7/linux` with `ll`/`sc` kernel emulation) AND on generic MIPS32.
///
/// Rejects:
/// - `SPECIAL2` (`0x1C` — MIPS32 `mul`/`clz`/`clo`, which collide with R5900 MMI opcodes)
/// - `SPECIAL3` (`0x1F` — `MIPS32r2` `seb`/`seh`/`ext`/`ins`/`wsbh`, which collide with R5900 `sq`)
/// - `MIPS32r2` `rotr`/`rotrv` (`srl` with `rs=1` or `srlv` with `shamt=1`)
/// - All COP1/FPU instructions (`0x11`, `0x31`, `0x35`, `0x39`, `0x3D`)
#[must_use]
pub const fn is_strict_r5900_insn(word: u32) -> bool {
    let op = (word >> 26) & 0x3F;
    let rs = (word >> 21) & 0x1F;
    let rt = (word >> 16) & 0x1F;
    let sa = (word >> 6) & 0x1F;
    let funct = word & 0x3F;

    match op {
        // SPECIAL
        0x00 => match funct {
            0x00 | 0x02 | 0x03 => rs == 0, // sll/srl/sra (srl with rs==1 is MIPS32r2 rotr!)
            0x0F => matches!(sa, 0 | 16),  // sync / sync.p
            0x04 | 0x06 | 0x07 | 0x08 | 0x09 | 0x0A | 0x0B | 0x21 | 0x23..=0x27 | 0x2A | 0x2B => {
                sa == 0
            } // shifts/ALU/movz/movn/jr/jalr (reject jr.hb/jalr.hb)
            0x10 | 0x12 | 0x18..=0x1B | 0x34 | 0x36 => true, // mfhi/mflo/mult/div/teq/tne
            _ => false,
        },
        // REGIMM: bltz, bgez, bgezal
        0x01 => matches!(rt, 0x00 | 0x01 | 0x11),
        // blez / bgtz require rt == 0
        0x06 | 0x07 => rt == 0,
        // lui requires rs == 0
        0x0F => rs == 0,
        // Branches, ALU immediates, scalar/unaligned loads & stores, and MIPS II ll/sc
        0x04 | 0x05 | 0x09..=0x0E | 0x20..=0x26 | 0x28..=0x2B | 0x2E | 0x30 | 0x38 => true,
        // Everything else (SPECIAL2=0x1C, SPECIAL3=0x1F, COP1=0x11/0x31/0x39, etc.) rejected!
        _ => false,
    }
}
