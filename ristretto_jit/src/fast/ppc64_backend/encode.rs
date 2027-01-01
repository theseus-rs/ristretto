//! Strict Power ISA 2.02 + VMX/`AltiVec` 32-bit big-endian instruction encoder.
//!
//! Every instruction emitted by this module is legal on `PowerPC` 970 (G5) and Cell Broadband
//! Engine PPE (`PlayStation` 3). Power7/Power8/Power9/Power10-only instructions (`popcntd`,
//! `popcntw`, `isel`, `ldbrx`, `stdbrx`, `fcfids`, `fctiduz`, VSX, etc.) are intentionally
//! absent and rejected by [`is_strict_isa_202_or_vmx`].

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "PowerPC64 32-bit instruction word encoder extracts fixed-width immediate bitfields"
)]

use super::regs::{Fpr, Gpr, Vr};

/// PowerPC Condition Register bit indices inside CR0 (`0..=3`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum CrBit {
    /// Less than (`LT`, bit 0 of CR0).
    Lt = 0,
    /// Greater than (`GT`, bit 1 of CR0).
    Gt = 1,
    /// Equal (`EQ`, bit 2 of CR0).
    Eq = 2,
    /// Summary overflow / unordered (`SO`/`UN`, bit 3 of CR0).
    So = 3,
}

/// PowerPC branch condition (`BO`, `BI`) pair for `bc` instructions on CR0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BranchCond {
    /// `true` = branch if CR bit is 1 (`BO = 12`), `false` = branch if CR bit is 0 (`BO = 4`).
    pub(crate) branch_if_set: bool,
    /// Bit index in CR0 (`0..=3`).
    pub(crate) bit: CrBit,
}

impl BranchCond {
    pub(crate) const EQ: Self = Self {
        branch_if_set: true,
        bit: CrBit::Eq,
    };
    pub(crate) const NE: Self = Self {
        branch_if_set: false,
        bit: CrBit::Eq,
    };
    pub(crate) const LT: Self = Self {
        branch_if_set: true,
        bit: CrBit::Lt,
    };
    pub(crate) const GE: Self = Self {
        branch_if_set: false,
        bit: CrBit::Lt,
    };
    pub(crate) const GT: Self = Self {
        branch_if_set: true,
        bit: CrBit::Gt,
    };
    pub(crate) const LE: Self = Self {
        branch_if_set: false,
        bit: CrBit::Gt,
    };
    pub(crate) const SO: Self = Self {
        branch_if_set: true,
        bit: CrBit::So,
    };
    pub(crate) const NS: Self = Self {
        branch_if_set: false,
        bit: CrBit::So,
    };

    /// Encodes the 5-bit `BO` field with optional Power ISA 2.02 static branch prediction hint
    /// (`at`: `Some(true)` = likely taken `+`, `Some(false)` = likely not taken `-`, `None` = default).
    #[inline]
    pub(crate) const fn bo(self, likely_taken: Option<bool>) -> u32 {
        let base = if self.branch_if_set { 12u32 } else { 4u32 };
        match likely_taken {
            None => base,
            // Power ISA 2.02 `at` bits (bits 3..4 of BO): `10` = not taken, `11` = taken.
            Some(false) => base | 0b00010,
            Some(true) => base | 0b00011,
        }
    }

    /// Returns the logical negation of this condition.
    #[inline]
    pub(crate) const fn invert(self) -> Self {
        Self {
            branch_if_set: !self.branch_if_set,
            bit: self.bit,
        }
    }
}

/// Big-endian 32-bit PowerPC machine code buffer with branch fixup support.
#[derive(Clone, Debug, Default)]
pub(crate) struct CodeSink {
    bytes: Vec<u8>,
}

impl CodeSink {
    /// Creates an empty sink with preallocated byte capacity.
    #[must_use]
    pub(crate) fn with_capacity(bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes),
        }
    }

    /// Current byte offset in the emitted stream.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Consumes the sink and returns the emitted big-endian machine code bytes.
    #[inline]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Returns a slice of the currently emitted bytes.
    #[inline]
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Appends a single 32-bit big-endian PowerPC instruction word.
    #[inline]
    pub(crate) fn emit(&mut self, word: u32) {
        self.bytes.extend_from_slice(&word.to_be_bytes());
    }

    /// Appends raw bytes (e.g. constant pool data or jump table offsets).
    #[inline]
    pub(crate) fn emit_raw_bytes(&mut self, data: &[u8]) {
        self.bytes.extend_from_slice(data);
    }

    /// Pads with `nop` (`ori r0, r0, 0`) until `self.len()` is aligned to `align` bytes.
    pub(crate) fn align_with_nops(&mut self, align: usize) {
        debug_assert!(align.is_power_of_two() && align >= 4);
        while !self.bytes.len().is_multiple_of(align) {
            self.nop();
        }
    }

    /// Overwrites a previously emitted 32-bit instruction word at byte offset `offset`.
    #[inline]
    pub(crate) fn patch_u32(&mut self, offset: usize, word: u32) {
        let be = word.to_be_bytes();
        if let Some(slot) = self.bytes.get_mut(offset..offset + 4) {
            slot.copy_from_slice(&be);
        }
    }

    /// Overwrites a 32-bit signed integer at byte offset `offset` (e.g. jump table entry).
    #[inline]
    pub(crate) fn patch_i32(&mut self, offset: usize, val: i32) {
        self.patch_u32(offset, val.cast_unsigned());
    }

    // -----------------------------------------------------------------------
    // Low-level Power ISA 2.02 instruction formats
    // -----------------------------------------------------------------------

    #[inline]
    fn d_form(op: u32, rt: u8, ra: u8, d: i16) -> u32 {
        (op << 26) | (u32::from(rt) << 21) | (u32::from(ra) << 16) | u32::from(d.cast_unsigned())
    }

    #[inline]
    fn d_form_u(op: u32, rt: u8, ra: u8, ui: u16) -> u32 {
        (op << 26) | (u32::from(rt) << 21) | (u32::from(ra) << 16) | u32::from(ui)
    }

    #[inline]
    fn ds_form(op: u32, rt: u8, ra: u8, ds: i16, xo: u32) -> u32 {
        debug_assert!(ds.trailing_zeros() >= 2);
        (op << 26)
            | (u32::from(rt) << 21)
            | (u32::from(ra) << 16)
            | (u32::from(ds.cast_unsigned()) & 0xFFFC)
            | (xo & 3)
    }

    #[inline]
    fn x_form(op: u32, a: u8, b: u8, c: u8, xo: u32, rc: bool) -> u32 {
        (op << 26)
            | (u32::from(a) << 21)
            | (u32::from(b) << 16)
            | (u32::from(c) << 11)
            | ((xo & 0x3FF) << 1)
            | u32::from(rc)
    }

    #[inline]
    fn xo_form(op: u32, rt: u8, ra: u8, rb: u8, oe: bool, xo: u32, rc: bool) -> u32 {
        (op << 26)
            | (u32::from(rt) << 21)
            | (u32::from(ra) << 16)
            | (u32::from(rb) << 11)
            | (u32::from(oe) << 10)
            | ((xo & 0x1FF) << 1)
            | u32::from(rc)
    }

    #[inline]
    fn m_form(op: u32, rs: u8, ra: u8, sh: u8, mb: u8, me: u8, rc: bool) -> u32 {
        (op << 26)
            | (u32::from(rs) << 21)
            | (u32::from(ra) << 16)
            | (u32::from(sh & 31) << 11)
            | (u32::from(mb & 31) << 6)
            | (u32::from(me & 31) << 1)
            | u32::from(rc)
    }

    #[inline]
    fn md_form(op: u32, rs: u8, ra: u8, sh: u8, mb_or_me: u8, xo: u32, rc: bool) -> u32 {
        let sh_lo = u32::from(sh & 31);
        let sh_hi = u32::from((sh >> 5) & 1);
        // Split 6-bit mb/me field: bits [0..=4] stored in inst[21..=25], bit 5 stored in inst[26].
        let m_split = (u32::from(mb_or_me & 31) << 1) | u32::from((mb_or_me >> 5) & 1);
        (op << 26)
            | (u32::from(rs) << 21)
            | (u32::from(ra) << 16)
            | (sh_lo << 11)
            | (m_split << 5)
            | ((xo & 7) << 2)
            | (sh_hi << 1)
            | u32::from(rc)
    }

    #[inline]
    fn a_form(op: u32, frt: u8, fra: u8, frb: u8, frc: u8, xo: u32, rc: bool) -> u32 {
        (op << 26)
            | (u32::from(frt) << 21)
            | (u32::from(fra) << 16)
            | (u32::from(frb) << 11)
            | (u32::from(frc) << 6)
            | ((xo & 31) << 1)
            | u32::from(rc)
    }

    #[inline]
    fn vx_form(vt: u8, va: u8, vb: u8, xo: u32) -> u32 {
        (4u32 << 26)
            | (u32::from(vt) << 21)
            | (u32::from(va) << 16)
            | (u32::from(vb) << 11)
            | (xo & 0x7FF)
    }

    #[inline]
    fn va_form(vt: u8, va: u8, vb: u8, vc: u8, xo: u32) -> u32 {
        (4u32 << 26)
            | (u32::from(vt) << 21)
            | (u32::from(va) << 16)
            | (u32::from(vb) << 11)
            | (u32::from(vc) << 6)
            | (xo & 0x3F)
    }

    #[inline]
    fn vxr_form(vt: u8, va: u8, vb: u8, rc: bool, xo: u32) -> u32 {
        (4u32 << 26)
            | (u32::from(vt) << 21)
            | (u32::from(va) << 16)
            | (u32::from(vb) << 11)
            | (u32::from(rc) << 10)
            | (xo & 0x3FF)
    }

    // -----------------------------------------------------------------------
    // Control flow & special-purpose registers
    // -----------------------------------------------------------------------

    /// `nop` (`ori r0, r0, 0`).
    #[inline]
    pub(crate) fn nop(&mut self) {
        self.ori(Gpr::R0, Gpr::R0, 0);
    }

    /// `trap` (`tw 31, r0, r0` -> `0x7FE0_0008`).
    #[inline]
    pub(crate) fn trap(&mut self) {
        self.emit(0x7FE0_0008);
    }

    /// `b target_rel_bytes` (signed 26-bit byte displacement, multiple of 4).
    #[inline]
    pub(crate) fn b(&mut self, rel_bytes: i32) {
        self.emit(Self::encode_b(rel_bytes, false));
    }

    /// `bl target_rel_bytes` (branch and link, signed 26-bit byte displacement).
    #[inline]
    pub(crate) fn bl(&mut self, rel_bytes: i32) {
        self.emit(Self::encode_b(rel_bytes, true));
    }

    /// Encodes `b` or `bl` instruction word for a 4-byte-aligned displacement.
    #[inline]
    pub(crate) const fn encode_b(rel_bytes: i32, lk: bool) -> u32 {
        debug_assert!(rel_bytes.trailing_zeros() >= 2);
        (18u32 << 26) | (rel_bytes.cast_unsigned() & 0x03FF_FFFC) | (lk as u32)
    }

    /// `bc BO, BI, rel_bytes` (signed 16-bit byte displacement, multiple of 4).
    #[inline]
    pub(crate) fn bc(&mut self, cond: BranchCond, likely_taken: Option<bool>, rel_bytes: i16) {
        self.emit(Self::encode_bc(cond, likely_taken, rel_bytes));
    }

    /// Encodes `bc` instruction word for a 4-byte-aligned 16-bit displacement.
    #[inline]
    pub(crate) fn encode_bc(cond: BranchCond, likely_taken: Option<bool>, rel_bytes: i16) -> u32 {
        debug_assert!(rel_bytes.trailing_zeros() >= 2);
        (16u32 << 26)
            | (cond.bo(likely_taken) << 21)
            | ((cond.bit as u32) << 16)
            | (u32::from(rel_bytes.cast_unsigned()) & 0xFFFC)
    }

    /// `bcl 20, 31, $+4`: Power ISA 2.02 PC-acquisition idiom that puts next PC into LR
    /// **without** pushing onto Cell PPE / PowerPC 970's hardware link-stack predictor.
    #[inline]
    pub(crate) fn bcl_get_pc(&mut self) {
        self.emit((16u32 << 26) | (20u32 << 21) | (31u32 << 16) | 4 | 1);
    }

    /// `blr` (`bclr 20, 0, 0`).
    #[inline]
    pub(crate) fn blr(&mut self) {
        self.emit(0x4E80_0020);
    }

    /// `bctr` (`bcctr 20, 0, 0`).
    #[inline]
    pub(crate) fn bctr(&mut self) {
        self.emit(0x4E80_0420);
    }

    /// `bctrl` (`bcctrl 20, 0, 0`).
    #[inline]
    pub(crate) fn bctrl(&mut self) {
        self.emit(0x4E80_0421);
    }

    /// `mflr rt`.
    #[inline]
    pub(crate) fn mflr(&mut self, rt: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), 8, 0, 339, false));
    }

    /// `mtlr rs`.
    #[inline]
    pub(crate) fn mtlr(&mut self, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), 8, 0, 467, false));
    }

    /// `mtctr rs`.
    #[inline]
    pub(crate) fn mtctr(&mut self, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), 9, 0, 467, false));
    }

    /// `mfcr rt`.
    #[inline]
    pub(crate) fn mfcr(&mut self, rt: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), 0, 0, 19, false));
    }

    /// `mfocrf rt, fxm` — Power ISA 2.01 / 2.02 (PowerPC 970 & Cell PPE) single-CR-field move
    /// (`bit 20 = 1`, `fxm` one-hot: `0x80` = CR0, `0x02` = CR6). Avoids Cell PPE's full-CR
    /// serializing `mfcr` stall!
    #[inline]
    pub(crate) fn mfocrf(&mut self, rt: Gpr, fxm: u8) {
        self.emit(
            (31u32 << 26)
                | (u32::from(rt.hw()) << 21)
                | (1u32 << 20)
                | (u32::from(fxm) << 12)
                | (19u32 << 1),
        );
    }

    /// `mtcrf fxm, rs`.
    #[inline]
    pub(crate) fn mtcrf(&mut self, fxm: u8, rs: Gpr) {
        self.emit((31u32 << 26) | (u32::from(rs.hw()) << 21) | (u32::from(fxm) << 12) | (144 << 1));
    }

    // -----------------------------------------------------------------------
    // Integer arithmetic, logic, shifts, rotates, compares
    // -----------------------------------------------------------------------

    /// `li rt, imm16` (`addi rt, 0, imm16`).
    #[inline]
    pub(crate) fn li(&mut self, rt: Gpr, imm: i16) {
        self.emit(Self::d_form(14, rt.hw(), 0, imm));
    }

    /// `lis rt, imm16` (`addis rt, 0, imm16`).
    #[inline]
    pub(crate) fn lis(&mut self, rt: Gpr, imm: i16) {
        self.emit(Self::d_form(15, rt.hw(), 0, imm));
    }

    /// `mr ra, rs` (`or ra, rs, rs`).
    #[inline]
    pub(crate) fn mr(&mut self, dst: Gpr, src: Gpr) {
        if dst != src {
            self.or(dst, src, src);
        }
    }

    /// Materializes an arbitrary 64-bit constant into `dst` in 1..=5 instructions.
    pub(crate) fn load_imm64(&mut self, dst: Gpr, val: u64) {
        let s = val.cast_signed();
        if let Ok(imm16) = i16::try_from(s) {
            self.li(dst, imm16);
            return;
        }
        if let Ok(imm32) = i32::try_from(s) {
            let hi = (imm32 >> 16) as i16;
            let lo = (imm32 as u32 & 0xFFFF) as u16;
            self.lis(dst, hi);
            if lo != 0 {
                self.ori(dst, dst, lo);
            }
            return;
        }
        if (val >> 32) == 0 {
            // Unsigned 32-bit value with bit 31 set: `lis` would sign-extend, so clear upper 32.
            let hi = ((val >> 16) as u16).cast_signed();
            let lo = (val & 0xFFFF) as u16;
            self.lis(dst, hi);
            if lo != 0 {
                self.ori(dst, dst, lo);
            }
            self.rldicl(dst, dst, 0, 32);
            return;
        }
        // Full 64-bit materialization: upper 32 -> shift left 32 -> or lower 32.
        let hi32 = (val >> 32) as u32;
        let lo32 = val as u32;
        let hi_hi = ((hi32 >> 16) as u16).cast_signed();
        let hi_lo = (hi32 & 0xFFFF) as u16;
        if let Ok(hi_s16) = i16::try_from(hi32.cast_signed()) {
            self.li(dst, hi_s16);
        } else {
            self.lis(dst, hi_hi);
            if hi_lo != 0 {
                self.ori(dst, dst, hi_lo);
            }
        }
        self.sldi(dst, dst, 32);
        let lo_hi = (lo32 >> 16) as u16;
        let lo_lo = (lo32 & 0xFFFF) as u16;
        if lo_hi != 0 {
            self.oris(dst, dst, lo_hi);
        }
        if lo_lo != 0 {
            self.ori(dst, dst, lo_lo);
        }
    }

    /// Emits a fixed 5-instruction 64-bit immediate load (`lis; ori; sldi 32; oris; ori`) so
    /// external helper addresses can be patched in-place at relocation time.
    pub(crate) fn load_imm64_patchable(&mut self, dst: Gpr, val: u64) {
        let w3 = ((val >> 48) as u16).cast_signed();
        let w2 = ((val >> 32) & 0xFFFF) as u16;
        let w1 = ((val >> 16) & 0xFFFF) as u16;
        let w0 = (val & 0xFFFF) as u16;
        self.lis(dst, w3);
        self.ori(dst, dst, w2);
        self.sldi(dst, dst, 32);
        self.oris(dst, dst, w1);
        self.ori(dst, dst, w0);
    }

    /// Patches a 5-instruction [`Self::load_imm64_patchable`] sequence at `offset` in `buf`.
    pub(crate) fn patch_imm64_at(buf: &mut [u8], offset: usize, dst: Gpr, val: u64) {
        let mut tmp = Self::with_capacity(20);
        tmp.load_imm64_patchable(dst, val);
        if let Some(slot) = buf.get_mut(offset..offset + 20) {
            slot.copy_from_slice(tmp.as_bytes());
        }
    }

    /// `addi rt, ra, si` (note: `ra` must NOT be `r0` for addition!).
    #[inline]
    pub(crate) fn addi(&mut self, rt: Gpr, ra: Gpr, si: i16) {
        debug_assert_ne!(ra, Gpr::R0, "addi with ra=r0 behaves as li");
        self.emit(Self::d_form(14, rt.hw(), ra.hw(), si));
    }

    /// `addis rt, ra, si` (note: `ra` must NOT be `r0`).
    #[inline]
    pub(crate) fn addis(&mut self, rt: Gpr, ra: Gpr, si: i16) {
        debug_assert_ne!(ra, Gpr::R0, "addis with ra=r0 behaves as lis");
        self.emit(Self::d_form(15, rt.hw(), ra.hw(), si));
    }

    /// `addic rt, ra, si` (sets XER.CA).
    #[inline]
    pub(crate) fn addic(&mut self, rt: Gpr, ra: Gpr, si: i16) {
        self.emit(Self::d_form(12, rt.hw(), ra.hw(), si));
    }

    /// `subfic rt, ra, si` (`rt = si - ra`, sets XER.CA).
    #[inline]
    pub(crate) fn subfic(&mut self, rt: Gpr, ra: Gpr, si: i16) {
        self.emit(Self::d_form(8, rt.hw(), ra.hw(), si));
    }

    /// `mulli rt, ra, si`.
    #[inline]
    pub(crate) fn mulli(&mut self, rt: Gpr, ra: Gpr, si: i16) {
        self.emit(Self::d_form(7, rt.hw(), ra.hw(), si));
    }

    /// `ori ra, rs, ui`.
    #[inline]
    pub(crate) fn ori(&mut self, ra: Gpr, rs: Gpr, ui: u16) {
        self.emit(Self::d_form_u(24, rs.hw(), ra.hw(), ui));
    }

    /// `oris ra, rs, ui`.
    #[inline]
    pub(crate) fn oris(&mut self, ra: Gpr, rs: Gpr, ui: u16) {
        self.emit(Self::d_form_u(25, rs.hw(), ra.hw(), ui));
    }

    /// `xori ra, rs, ui`.
    #[inline]
    pub(crate) fn xori(&mut self, ra: Gpr, rs: Gpr, ui: u16) {
        self.emit(Self::d_form_u(26, rs.hw(), ra.hw(), ui));
    }

    /// `xoris ra, rs, ui`.
    #[inline]
    pub(crate) fn xoris(&mut self, ra: Gpr, rs: Gpr, ui: u16) {
        self.emit(Self::d_form_u(27, rs.hw(), ra.hw(), ui));
    }

    /// `andi. ra, rs, ui` (sets CR0).
    #[inline]
    pub(crate) fn andi_dot(&mut self, ra: Gpr, rs: Gpr, ui: u16) {
        self.emit(Self::d_form_u(28, rs.hw(), ra.hw(), ui));
    }

    /// `andis. ra, rs, ui` (sets CR0).
    #[inline]
    pub(crate) fn andis_dot(&mut self, ra: Gpr, rs: Gpr, ui: u16) {
        self.emit(Self::d_form_u(29, rs.hw(), ra.hw(), ui));
    }

    /// `add rt, ra, rb`.
    #[inline]
    pub(crate) fn add(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            266,
            false,
        ));
    }

    /// `subf rt, ra, rb` (**computes `rb - ra`**!).
    #[inline]
    pub(crate) fn subf(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            40,
            false,
        ));
    }

    /// `subfc rt, ra, rb` (`rt = rb - ra`, sets XER.CA).
    #[inline]
    pub(crate) fn subfc(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            8,
            false,
        ));
    }

    /// `subfe rt, ra, rb` (`rt = ~ra + rb + CA`, sets XER.CA).
    #[inline]
    pub(crate) fn subfe(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            136,
            false,
        ));
    }

    /// `neg rt, ra`.
    #[inline]
    pub(crate) fn neg(&mut self, rt: Gpr, ra: Gpr) {
        self.emit(Self::xo_form(31, rt.hw(), ra.hw(), 0, false, 104, false));
    }

    /// `mullw rt, ra, rb` (32-bit multiply).
    #[inline]
    pub(crate) fn mullw(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            235,
            false,
        ));
    }

    /// `mulld rt, ra, rb` (64-bit multiply).
    #[inline]
    pub(crate) fn mulld(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            233,
            false,
        ));
    }

    /// `mulhw rt, ra, rb` (signed 32×32 -> upper 32 bits, Power ISA 2.02).
    #[inline]
    pub(crate) fn mulhw(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            75,
            false,
        ));
    }

    /// `mulhwu rt, ra, rb` (unsigned 32×32 -> upper 32 bits, Power ISA 2.02).
    #[inline]
    pub(crate) fn mulhwu(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            11,
            false,
        ));
    }

    /// `mulhd rt, ra, rb` (signed 64×64 -> upper 64 bits, Power ISA 2.02).
    #[inline]
    pub(crate) fn mulhd(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            73,
            false,
        ));
    }

    /// `mulhdu rt, ra, rb` (unsigned 64×64 -> upper 64 bits, Power ISA 2.02).
    #[inline]
    pub(crate) fn mulhdu(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            9,
            false,
        ));
    }

    /// `divw rt, ra, rb` (signed 32-bit divide `ra / rb`).
    #[inline]
    pub(crate) fn divw(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            491,
            false,
        ));
    }

    /// `divwu rt, ra, rb` (unsigned 32-bit divide `ra / rb`).
    #[inline]
    pub(crate) fn divwu(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            459,
            false,
        ));
    }

    /// `divd rt, ra, rb` (signed 64-bit divide `ra / rb`).
    #[inline]
    pub(crate) fn divd(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            489,
            false,
        ));
    }

    /// `divdu rt, ra, rb` (unsigned 64-bit divide `ra / rb`).
    #[inline]
    pub(crate) fn divdu(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::xo_form(
            31,
            rt.hw(),
            ra.hw(),
            rb.hw(),
            false,
            457,
            false,
        ));
    }

    /// `and ra, rs, rb`.
    #[inline]
    pub(crate) fn and(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 28, false));
    }

    /// `andc ra, rs, rb` (`ra = rs & !rb`).
    #[inline]
    pub(crate) fn andc(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 60, false));
    }

    /// `or ra, rs, rb`.
    #[inline]
    pub(crate) fn or(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 444, false));
    }

    /// `xor ra, rs, rb`.
    #[inline]
    pub(crate) fn xor(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 316, false));
    }

    /// `nor ra, rs, rb` (`not ra, rs` = `nor ra, rs, rs`).
    #[inline]
    pub(crate) fn nor(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 124, false));
    }

    /// `extsb ra, rs` (sign-extend 8 -> 64).
    #[inline]
    pub(crate) fn extsb(&mut self, ra: Gpr, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), 0, 954, false));
    }

    /// `extsh ra, rs` (sign-extend 16 -> 64).
    #[inline]
    pub(crate) fn extsh(&mut self, ra: Gpr, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), 0, 922, false));
    }

    /// `extsw ra, rs` (sign-extend 32 -> 64).
    #[inline]
    pub(crate) fn extsw(&mut self, ra: Gpr, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), 0, 986, false));
    }

    /// `cntlzw ra, rs` (32-bit count leading zeros).
    #[inline]
    pub(crate) fn cntlzw(&mut self, ra: Gpr, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), 0, 26, false));
    }

    /// `cntlzd ra, rs` (64-bit count leading zeros).
    #[inline]
    pub(crate) fn cntlzd(&mut self, ra: Gpr, rs: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), 0, 58, false));
    }

    /// `slw ra, rs, rb` (32-bit shift left logical).
    #[inline]
    pub(crate) fn slw(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 24, false));
    }

    /// `srw ra, rs, rb` (32-bit shift right logical).
    #[inline]
    pub(crate) fn srw(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 536, false));
    }

    /// `sraw ra, rs, rb` (32-bit shift right arithmetic).
    #[inline]
    pub(crate) fn sraw(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 792, false));
    }

    /// `srawi ra, rs, sh` (32-bit shift right arithmetic immediate).
    #[inline]
    pub(crate) fn srawi(&mut self, ra: Gpr, rs: Gpr, sh: u8) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), sh & 31, 824, false));
    }

    /// `sld ra, rs, rb` (64-bit shift left logical).
    #[inline]
    pub(crate) fn sld(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 27, false));
    }

    /// `srd ra, rs, rb` (64-bit shift right logical).
    #[inline]
    pub(crate) fn srd(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 539, false));
    }

    /// `srad ra, rs, rb` (64-bit shift right arithmetic).
    #[inline]
    pub(crate) fn srad(&mut self, ra: Gpr, rs: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 794, false));
    }

    /// `sradi ra, rs, sh` (64-bit shift right arithmetic immediate, `sh` in `0..=63`).
    #[inline]
    pub(crate) fn sradi(&mut self, ra: Gpr, rs: Gpr, sh: u8) {
        let sh_lo = u32::from(sh & 31);
        let sh_hi = u32::from((sh >> 5) & 1);
        self.emit(
            (31u32 << 26)
                | (u32::from(rs.hw()) << 21)
                | (u32::from(ra.hw()) << 16)
                | (sh_lo << 11)
                | (413u32 << 2)
                | (sh_hi << 1),
        );
    }

    /// `rlwinm ra, rs, sh, mb, me`.
    #[inline]
    pub(crate) fn rlwinm(&mut self, ra: Gpr, rs: Gpr, sh: u8, mb: u8, me: u8) {
        self.emit(Self::m_form(21, rs.hw(), ra.hw(), sh, mb, me, false));
    }

    /// `rlwimi ra, rs, sh, mb, me`.
    #[inline]
    pub(crate) fn rlwimi(&mut self, ra: Gpr, rs: Gpr, sh: u8, mb: u8, me: u8) {
        self.emit(Self::m_form(20, rs.hw(), ra.hw(), sh, mb, me, false));
    }

    /// `rlwnm ra, rs, rb, mb, me`.
    #[inline]
    pub(crate) fn rlwnm(&mut self, ra: Gpr, rs: Gpr, rb: Gpr, mb: u8, me: u8) {
        self.emit(Self::m_form(23, rs.hw(), ra.hw(), rb.hw(), mb, me, false));
    }

    /// `rldicl ra, rs, sh, mb` (rotate left doubleword immediate then clear left).
    #[inline]
    pub(crate) fn rldicl(&mut self, ra: Gpr, rs: Gpr, sh: u8, mb: u8) {
        self.emit(Self::md_form(30, rs.hw(), ra.hw(), sh, mb, 0, false));
    }

    /// `rldicr ra, rs, sh, me` (rotate left doubleword immediate then clear right).
    #[inline]
    pub(crate) fn rldicr(&mut self, ra: Gpr, rs: Gpr, sh: u8, me: u8) {
        self.emit(Self::md_form(30, rs.hw(), ra.hw(), sh, me, 1, false));
    }

    /// `rldimi ra, rs, sh, mb` (rotate left doubleword immediate then mask insert).
    #[inline]
    pub(crate) fn rldimi(&mut self, ra: Gpr, rs: Gpr, sh: u8, mb: u8) {
        self.emit(Self::md_form(30, rs.hw(), ra.hw(), sh, mb, 3, false));
    }

    /// `rldcl ra, rs, rb, mb` (rotate left doubleword then clear left; `mb = 0` is 64-bit `rotl`).
    #[inline]
    pub(crate) fn rldcl(&mut self, ra: Gpr, rs: Gpr, rb: Gpr, mb: u8) {
        let m_split = (u32::from(mb & 31) << 1) | u32::from((mb >> 5) & 1);
        self.emit(
            (30u32 << 26)
                | (u32::from(rs.hw()) << 21)
                | (u32::from(ra.hw()) << 16)
                | (u32::from(rb.hw()) << 11)
                | (m_split << 5)
                | (8u32 << 1),
        );
    }

    /// `sldi ra, rs, n` (`rldicr ra, rs, n, 63 - n`), `n` in `0..=63`.
    #[inline]
    pub(crate) fn sldi(&mut self, ra: Gpr, rs: Gpr, n: u8) {
        let n = n & 63;
        if n == 0 {
            self.mr(ra, rs);
        } else {
            self.rldicr(ra, rs, n, 63 - n);
        }
    }

    /// `srdi ra, rs, n` (`rldicl ra, rs, 64 - n, n`), `n` in `0..=63`.
    #[inline]
    pub(crate) fn srdi(&mut self, ra: Gpr, rs: Gpr, n: u8) {
        let n = n & 63;
        if n == 0 {
            self.mr(ra, rs);
        } else {
            self.rldicl(ra, rs, 64 - n, n);
        }
    }

    /// `slwi ra, rs, n` (`rlwinm ra, rs, n, 0, 31 - n`).
    #[inline]
    pub(crate) fn slwi(&mut self, ra: Gpr, rs: Gpr, n: u8) {
        let n = n & 31;
        self.rlwinm(ra, rs, n, 0, 31 - n);
    }

    /// `srwi ra, rs, n` (`rlwinm ra, rs, 32 - n, n, 31`).
    #[inline]
    pub(crate) fn srwi(&mut self, ra: Gpr, rs: Gpr, n: u8) {
        let n = n & 31;
        if n == 0 {
            self.rlwinm(ra, rs, 0, 0, 31);
        } else {
            self.rlwinm(ra, rs, 32 - n, n, 31);
        }
    }

    /// `cmpw cr0, ra, rb` (signed 32-bit compare).
    #[inline]
    pub(crate) fn cmpw(&mut self, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, 0, ra.hw(), rb.hw(), 0, false));
    }

    /// `cmpd cr0, ra, rb` (signed 64-bit compare, L=1).
    #[inline]
    pub(crate) fn cmpd(&mut self, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, 1, ra.hw(), rb.hw(), 0, false));
    }

    /// `cmplw cr0, ra, rb` (unsigned 32-bit compare).
    #[inline]
    pub(crate) fn cmplw(&mut self, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, 0, ra.hw(), rb.hw(), 32, false));
    }

    /// `cmpld cr0, ra, rb` (unsigned 64-bit compare, L=1).
    #[inline]
    pub(crate) fn cmpld(&mut self, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, 1, ra.hw(), rb.hw(), 32, false));
    }

    /// `cmpwi cr0, ra, si` (signed 32-bit compare immediate).
    #[inline]
    pub(crate) fn cmpwi(&mut self, ra: Gpr, si: i16) {
        self.emit(Self::d_form(11, 0, ra.hw(), si));
    }

    /// `cmpdi cr0, ra, si` (signed 64-bit compare immediate, L=1).
    #[inline]
    pub(crate) fn cmpdi(&mut self, ra: Gpr, si: i16) {
        self.emit(Self::d_form(11, 1, ra.hw(), si));
    }

    /// `cmplwi cr0, ra, ui` (unsigned 32-bit compare immediate).
    #[inline]
    pub(crate) fn cmplwi(&mut self, ra: Gpr, ui: u16) {
        self.emit(Self::d_form_u(10, 0, ra.hw(), ui));
    }

    /// `cmpldi cr0, ra, ui` (unsigned 64-bit compare immediate, L=1).
    #[inline]
    pub(crate) fn cmpldi(&mut self, ra: Gpr, ui: u16) {
        self.emit(Self::d_form_u(10, 1, ra.hw(), ui));
    }

    // -----------------------------------------------------------------------
    // Memory loads, stores, byte-reversed loads/stores, atomics & fences
    // -----------------------------------------------------------------------

    /// `lbz rt, d(ra)`.
    #[inline]
    pub(crate) fn lbz(&mut self, rt: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(34, rt.hw(), ra.hw(), d));
    }

    /// `lhz rt, d(ra)`.
    #[inline]
    pub(crate) fn lhz(&mut self, rt: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(40, rt.hw(), ra.hw(), d));
    }

    /// `lha rt, d(ra)`.
    #[inline]
    pub(crate) fn lha(&mut self, rt: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(42, rt.hw(), ra.hw(), d));
    }

    /// `lwz rt, d(ra)`.
    #[inline]
    pub(crate) fn lwz(&mut self, rt: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(32, rt.hw(), ra.hw(), d));
    }

    /// `lwa rt, ds(ra)` (4-byte aligned displacement).
    #[inline]
    pub(crate) fn lwa(&mut self, rt: Gpr, ds: i16, ra: Gpr) {
        self.emit(Self::ds_form(58, rt.hw(), ra.hw(), ds, 2));
    }

    /// `ld rt, ds(ra)` (4-byte aligned displacement).
    #[inline]
    pub(crate) fn ld(&mut self, rt: Gpr, ds: i16, ra: Gpr) {
        self.emit(Self::ds_form(58, rt.hw(), ra.hw(), ds, 0));
    }

    /// `stb rs, d(ra)`.
    #[inline]
    pub(crate) fn stb(&mut self, rs: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(38, rs.hw(), ra.hw(), d));
    }

    /// `sth rs, d(ra)`.
    #[inline]
    pub(crate) fn sth(&mut self, rs: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(44, rs.hw(), ra.hw(), d));
    }

    /// `stw rs, d(ra)`.
    #[inline]
    pub(crate) fn stw(&mut self, rs: Gpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(36, rs.hw(), ra.hw(), d));
    }

    /// `std rs, ds(ra)` (4-byte aligned displacement).
    #[inline]
    pub(crate) fn std(&mut self, rs: Gpr, ds: i16, ra: Gpr) {
        self.emit(Self::ds_form(62, rs.hw(), ra.hw(), ds, 0));
    }

    /// `stdu rs, ds(ra)` (store doubleword with update — stack frame push).
    #[inline]
    pub(crate) fn stdu(&mut self, rs: Gpr, ds: i16, ra: Gpr) {
        self.emit(Self::ds_form(62, rs.hw(), ra.hw(), ds, 1));
    }

    /// `stdux rs, ra, rb` (store doubleword with update indexed — large stack frame push).
    #[inline]
    pub(crate) fn stdux(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 181, false));
    }

    /// `lwax rt, ra, rb` (indexed sign-extended 32-bit load — used for jump tables & arrays).
    #[inline]
    pub(crate) fn lwax(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 341, false));
    }

    /// `lbzx rt, ra, rb` (indexed unsigned 8-bit load).
    #[inline]
    pub(crate) fn lbzx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 87, false));
    }

    /// `lhzx rt, ra, rb` (indexed unsigned 16-bit load).
    #[inline]
    pub(crate) fn lhzx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 279, false));
    }

    /// `lhax rt, ra, rb` (indexed signed 16-bit load).
    #[inline]
    pub(crate) fn lhax(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 343, false));
    }

    /// `lwzx rt, ra, rb` (indexed unsigned 32-bit load).
    #[inline]
    pub(crate) fn lwzx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 23, false));
    }

    /// `ldx rt, ra, rb` (indexed 64-bit load).
    #[inline]
    pub(crate) fn ldx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 21, false));
    }

    /// `stbx rs, ra, rb` (indexed 8-bit store).
    #[inline]
    pub(crate) fn stbx(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 215, false));
    }

    /// `sthx rs, ra, rb` (indexed 16-bit store).
    #[inline]
    pub(crate) fn sthx(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 407, false));
    }

    /// `stwx rs, ra, rb` (indexed 32-bit store).
    #[inline]
    pub(crate) fn stwx(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 151, false));
    }

    /// `stdx rs, ra, rb` (indexed 64-bit store).
    #[inline]
    pub(crate) fn stdx(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 149, false));
    }

    /// `lhbrx rt, ra, rb` — Power ISA 2.02 single-instruction 16-bit byte-reversed (LE) load!
    #[inline]
    pub(crate) fn lhbrx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 790, false));
    }

    /// `lwbrx rt, ra, rb` — Power ISA 2.02 single-instruction 32-bit byte-reversed (LE) load!
    #[inline]
    pub(crate) fn lwbrx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 534, false));
    }

    /// `sthbrx rs, ra, rb` — Power ISA 2.02 single-instruction 16-bit byte-reversed (LE) store!
    #[inline]
    pub(crate) fn sthbrx(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 918, false));
    }

    /// `stwbrx rs, ra, rb` — Power ISA 2.02 single-instruction 32-bit byte-reversed (LE) store!
    #[inline]
    pub(crate) fn stwbrx(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 662, false));
    }

    /// `lwarx rt, ra, rb` (32-bit load-linked).
    #[inline]
    pub(crate) fn lwarx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 20, false));
    }

    /// `ldarx rt, ra, rb` (64-bit load-linked).
    #[inline]
    pub(crate) fn ldarx(&mut self, rt: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rt.hw(), ra.hw(), rb.hw(), 84, false));
    }

    /// `stwcx. rs, ra, rb` (32-bit store-conditional, sets CR0).
    #[inline]
    pub(crate) fn stwcx_dot(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 150, true));
    }

    /// `stdcx. rs, ra, rb` (64-bit store-conditional, sets CR0).
    #[inline]
    pub(crate) fn stdcx_dot(&mut self, rs: Gpr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, rs.hw(), ra.hw(), rb.hw(), 214, true));
    }

    /// `sync` (`hwsync`, full memory barrier).
    #[inline]
    pub(crate) fn sync(&mut self) {
        self.emit(0x7C00_04AC);
    }

    /// `lwsync` (lightweight acquire/release memory barrier).
    #[inline]
    pub(crate) fn lwsync(&mut self) {
        self.emit(0x7C20_04AC);
    }

    /// `isync` (instruction synchronization barrier).
    #[inline]
    pub(crate) fn isync(&mut self) {
        self.emit(0x4C00_012C);
    }

    // -----------------------------------------------------------------------
    // Scalar Floating-Point (Power ISA 2.02)
    // -----------------------------------------------------------------------

    /// `lfs frt, d(ra)`.
    #[inline]
    pub(crate) fn lfs(&mut self, frt: Fpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(48, frt.hw(), ra.hw(), d));
    }

    /// `lfd frt, d(ra)`.
    #[inline]
    pub(crate) fn lfd(&mut self, frt: Fpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(50, frt.hw(), ra.hw(), d));
    }

    /// `stfs frs, d(ra)`.
    #[inline]
    pub(crate) fn stfs(&mut self, frs: Fpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(52, frs.hw(), ra.hw(), d));
    }

    /// `stfd frs, d(ra)`.
    #[inline]
    pub(crate) fn stfd(&mut self, frs: Fpr, d: i16, ra: Gpr) {
        self.emit(Self::d_form(54, frs.hw(), ra.hw(), d));
    }

    /// `fmr frt, frb`.
    #[inline]
    pub(crate) fn fmr(&mut self, frt: Fpr, frb: Fpr) {
        if frt != frb {
            self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 72, false));
        }
    }

    /// `fneg frt, frb`.
    #[inline]
    pub(crate) fn fneg(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 40, false));
    }

    /// `fabs frt, frb`.
    #[inline]
    pub(crate) fn fabs(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 264, false));
    }

    /// `frsp frt, frb` (round double to single).
    #[inline]
    pub(crate) fn frsp(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 12, false));
    }

    /// `fcfid frt, frb` (convert 64-bit signed int in FPR to F64 — Power ISA 2.02).
    #[inline]
    pub(crate) fn fcfid(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 846, false));
    }

    /// `fctiwz frt, frb` (convert FP to 32-bit signed int toward zero, saturating).
    #[inline]
    pub(crate) fn fctiwz(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 15, false));
    }

    /// `fctidz frt, frb` (convert FP to 64-bit signed int toward zero, saturating).
    #[inline]
    pub(crate) fn fctidz(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, frt.hw(), 0, frb.hw(), 815, false));
    }

    /// `fcmpu cr0, fra, frb`.
    #[inline]
    pub(crate) fn fcmpu(&mut self, fra: Fpr, frb: Fpr) {
        self.emit(Self::x_form(63, 0, fra.hw(), frb.hw(), 0, false));
    }

    /// `fadds frt, fra, frb`.
    #[inline]
    pub(crate) fn fadds(&mut self, frt: Fpr, fra: Fpr, frb: Fpr) {
        self.emit(Self::a_form(59, frt.hw(), fra.hw(), frb.hw(), 0, 21, false));
    }

    /// `fsubs frt, fra, frb`.
    #[inline]
    pub(crate) fn fsubs(&mut self, frt: Fpr, fra: Fpr, frb: Fpr) {
        self.emit(Self::a_form(59, frt.hw(), fra.hw(), frb.hw(), 0, 20, false));
    }

    /// `fmuls frt, fra, frc`.
    #[inline]
    pub(crate) fn fmuls(&mut self, frt: Fpr, fra: Fpr, frc: Fpr) {
        self.emit(Self::a_form(59, frt.hw(), fra.hw(), 0, frc.hw(), 25, false));
    }

    /// `fdivs frt, fra, frb`.
    #[inline]
    pub(crate) fn fdivs(&mut self, frt: Fpr, fra: Fpr, frb: Fpr) {
        self.emit(Self::a_form(59, frt.hw(), fra.hw(), frb.hw(), 0, 18, false));
    }

    /// `fsqrts frt, frb`.
    #[inline]
    pub(crate) fn fsqrts(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::a_form(59, frt.hw(), 0, frb.hw(), 0, 22, false));
    }

    /// `fmadds frt, fra, frc, frb` (`frt = fra * frc + frb`).
    #[inline]
    pub(crate) fn fmadds(&mut self, frt: Fpr, fra: Fpr, frc: Fpr, frb: Fpr) {
        self.emit(Self::a_form(
            59,
            frt.hw(),
            fra.hw(),
            frb.hw(),
            frc.hw(),
            29,
            false,
        ));
    }

    /// `fadd frt, fra, frb`.
    #[inline]
    pub(crate) fn fadd(&mut self, frt: Fpr, fra: Fpr, frb: Fpr) {
        self.emit(Self::a_form(63, frt.hw(), fra.hw(), frb.hw(), 0, 21, false));
    }

    /// `fsub frt, fra, frb`.
    #[inline]
    pub(crate) fn fsub(&mut self, frt: Fpr, fra: Fpr, frb: Fpr) {
        self.emit(Self::a_form(63, frt.hw(), fra.hw(), frb.hw(), 0, 20, false));
    }

    /// `fmul frt, fra, frc`.
    #[inline]
    pub(crate) fn fmul(&mut self, frt: Fpr, fra: Fpr, frc: Fpr) {
        self.emit(Self::a_form(63, frt.hw(), fra.hw(), 0, frc.hw(), 25, false));
    }

    /// `fdiv frt, fra, frb`.
    #[inline]
    pub(crate) fn fdiv(&mut self, frt: Fpr, fra: Fpr, frb: Fpr) {
        self.emit(Self::a_form(63, frt.hw(), fra.hw(), frb.hw(), 0, 18, false));
    }

    /// `fsqrt frt, frb`.
    #[inline]
    pub(crate) fn fsqrt(&mut self, frt: Fpr, frb: Fpr) {
        self.emit(Self::a_form(63, frt.hw(), 0, frb.hw(), 0, 22, false));
    }

    /// `fmadd frt, fra, frc, frb` (`frt = fra * frc + frb`).
    #[inline]
    pub(crate) fn fmadd(&mut self, frt: Fpr, fra: Fpr, frc: Fpr, frb: Fpr) {
        self.emit(Self::a_form(
            63,
            frt.hw(),
            fra.hw(),
            frb.hw(),
            frc.hw(),
            29,
            false,
        ));
    }

    // -----------------------------------------------------------------------
    // VMX / AltiVec 128-bit Vector Instructions (Power ISA 2.02 / Cell PPE)
    // -----------------------------------------------------------------------

    /// `lvx vt, ra, rb` (aligned 16-byte vector load; `ra = r0` means base 0).
    #[inline]
    pub(crate) fn lvx(&mut self, vt: Vr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, vt.hw(), ra.hw(), rb.hw(), 103, false));
    }

    /// `stvx vs, ra, rb` (aligned 16-byte vector store).
    #[inline]
    pub(crate) fn stvx(&mut self, vs: Vr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, vs.hw(), ra.hw(), rb.hw(), 231, false));
    }

    /// `lvsl vt, ra, rb` (load permute control vector for unaligned big-endian load).
    #[inline]
    pub(crate) fn lvsl(&mut self, vt: Vr, ra: Gpr, rb: Gpr) {
        self.emit(Self::x_form(31, vt.hw(), ra.hw(), rb.hw(), 6, false));
    }

    /// `vperm vt, va, vb, vc`.
    #[inline]
    pub(crate) fn vperm(&mut self, vt: Vr, va: Vr, vb: Vr, vc: Vr) {
        self.emit(Self::va_form(vt.hw(), va.hw(), vb.hw(), vc.hw(), 43));
    }

    /// `vsel vt, va, vb, vc` (bitwise select: bit=0 -> `va`, bit=1 -> `vb`).
    #[inline]
    pub(crate) fn vsel(&mut self, vt: Vr, va: Vr, vb: Vr, vc: Vr) {
        self.emit(Self::va_form(vt.hw(), va.hw(), vb.hw(), vc.hw(), 42));
    }

    /// `vmaddfp vt, va, vc, vb` (`vt = va * vc + vb`, 4 × F32).
    #[inline]
    pub(crate) fn vmaddfp(&mut self, vt: Vr, va: Vr, vc: Vr, vb: Vr) {
        self.emit(Self::va_form(vt.hw(), va.hw(), vb.hw(), vc.hw(), 46));
    }

    /// `vand vt, va, vb`.
    #[inline]
    pub(crate) fn vand(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1028));
    }

    /// `vandc vt, va, vb` (`vt = va & !vb`).
    #[inline]
    pub(crate) fn vandc(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1092));
    }

    /// `vor vt, va, vb` (also `vmr` when `va == vb`).
    #[inline]
    pub(crate) fn vor(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1156));
    }

    /// `vmr vt, vs` (`vor vt, vs, vs`).
    #[inline]
    pub(crate) fn vmr(&mut self, vt: Vr, vs: Vr) {
        if vt != vs {
            self.vor(vt, vs, vs);
        }
    }

    /// `vxor vt, va, vb`.
    #[inline]
    pub(crate) fn vxor(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1220));
    }

    /// `vnor vt, va, vb`.
    #[inline]
    pub(crate) fn vnor(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1284));
    }

    /// `vaddubm vt, va, vb` (16 × I8 add).
    #[inline]
    pub(crate) fn vaddubm(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 0));
    }

    /// `vadduhm vt, va, vb` (8 × I16 add).
    #[inline]
    pub(crate) fn vadduhm(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 64));
    }

    /// `vadduwm vt, va, vb` (4 × I32 add).
    #[inline]
    pub(crate) fn vadduwm(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 128));
    }

    /// `vsububm vt, va, vb` (16 × I8 sub).
    #[inline]
    pub(crate) fn vsububm(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1024));
    }

    /// `vsubuhm vt, va, vb` (8 × I16 sub).
    #[inline]
    pub(crate) fn vsubuhm(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1088));
    }

    /// `vsubuwm vt, va, vb` (4 × I32 sub).
    #[inline]
    pub(crate) fn vsubuwm(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1152));
    }

    /// `vaddsbs` / `vaddshs` / `vaddsws` (signed saturating add: 8/16/32-bit).
    #[inline]
    pub(crate) fn vaddsbs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 768));
    }
    #[inline]
    pub(crate) fn vaddshs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 832));
    }
    #[inline]
    pub(crate) fn vaddsws(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 896));
    }

    /// `vaddubs` / `vadduhs` / `vadduws` (unsigned saturating add).
    #[inline]
    pub(crate) fn vaddubs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 512));
    }
    #[inline]
    pub(crate) fn vadduhs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 576));
    }
    #[inline]
    pub(crate) fn vadduws(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 640));
    }

    /// `vsubsbs` / `vsubshs` / `vsubsws` (signed saturating sub).
    #[inline]
    pub(crate) fn vsubsbs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1792));
    }
    #[inline]
    pub(crate) fn vsubshs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1856));
    }
    #[inline]
    pub(crate) fn vsubsws(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1920));
    }

    /// `vsububs` / `vsubuhs` / `vsubuws` (unsigned saturating sub).
    #[inline]
    pub(crate) fn vsububs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1536));
    }
    #[inline]
    pub(crate) fn vsubuhs(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1600));
    }
    #[inline]
    pub(crate) fn vsubuws(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1664));
    }

    /// `vaddfp` / `vsubfp` / `vmaxfp` / `vminfp` (4 × F32).
    #[inline]
    pub(crate) fn vaddfp(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 10));
    }
    #[inline]
    pub(crate) fn vsubfp(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 74));
    }
    #[inline]
    pub(crate) fn vmaxfp(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1034));
    }
    #[inline]
    pub(crate) fn vminfp(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 1098));
    }

    /// Vector integer min/max (`vminsb`/`vmaxsb`/`vminsh`/`vmaxsh`/`vminsw`/`vmaxsw`/unsigned).
    #[inline]
    pub(crate) fn vmaxsb(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 258));
    }
    #[inline]
    pub(crate) fn vmaxsh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 322));
    }
    #[inline]
    pub(crate) fn vmaxsw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 386));
    }
    #[inline]
    pub(crate) fn vminsb(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 770));
    }
    #[inline]
    pub(crate) fn vminsh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 834));
    }
    #[inline]
    pub(crate) fn vminsw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 898));
    }
    #[inline]
    pub(crate) fn vmaxub(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 2));
    }
    #[inline]
    pub(crate) fn vmaxuh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 66));
    }
    #[inline]
    pub(crate) fn vmaxuw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 130));
    }
    #[inline]
    pub(crate) fn vminub(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 514));
    }
    #[inline]
    pub(crate) fn vminuh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 578));
    }
    #[inline]
    pub(crate) fn vminuw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 642));
    }

    /// Vector shifts (`vslb`/`vslh`/`vslw`/`vsrb`/`vsrh`/`vsrw`/`vsrab`/`vsrah`/`vsraw`).
    #[inline]
    pub(crate) fn vslb(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 260));
    }
    #[inline]
    pub(crate) fn vslh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 324));
    }
    #[inline]
    pub(crate) fn vslw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 388));
    }
    #[inline]
    pub(crate) fn vsrb(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 516));
    }
    #[inline]
    pub(crate) fn vsrh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 580));
    }
    #[inline]
    pub(crate) fn vsrw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 644));
    }
    #[inline]
    pub(crate) fn vsrab(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 772));
    }
    #[inline]
    pub(crate) fn vsrah(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 836));
    }
    #[inline]
    pub(crate) fn vsraw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 900));
    }

    /// Vector comparisons (`rc = true` sets CR6).
    #[inline]
    pub(crate) fn vcmpequb(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 6));
    }
    #[inline]
    pub(crate) fn vcmpequh(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 70));
    }
    #[inline]
    pub(crate) fn vcmpequw(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 134));
    }
    #[inline]
    pub(crate) fn vcmpgtsb(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 774));
    }
    #[inline]
    pub(crate) fn vcmpgtsh(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 838));
    }
    #[inline]
    pub(crate) fn vcmpgtsw(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 902));
    }
    #[inline]
    pub(crate) fn vcmpgtub(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 518));
    }
    #[inline]
    pub(crate) fn vcmpgtuh(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 582));
    }
    #[inline]
    pub(crate) fn vcmpgtuw(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 646));
    }
    #[inline]
    pub(crate) fn vcmpeqfp(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 198));
    }
    #[inline]
    pub(crate) fn vcmpgefp(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 454));
    }
    #[inline]
    pub(crate) fn vcmpgtfp(&mut self, vt: Vr, va: Vr, vb: Vr, rc: bool) {
        self.emit(Self::vxr_form(vt.hw(), va.hw(), vb.hw(), rc, 710));
    }

    /// Vector splat & unpack/pack (`vspltb`/`vsplth`/`vspltw`/`vspltis*`/`vupk*`/`vpk*`).
    #[inline]
    pub(crate) fn vspltb(&mut self, vt: Vr, vb: Vr, uimm: u8) {
        self.emit(Self::vx_form(vt.hw(), uimm & 15, vb.hw(), 524));
    }
    #[inline]
    pub(crate) fn vsplth(&mut self, vt: Vr, vb: Vr, uimm: u8) {
        self.emit(Self::vx_form(vt.hw(), uimm & 7, vb.hw(), 588));
    }
    #[inline]
    pub(crate) fn vspltw(&mut self, vt: Vr, vb: Vr, uimm: u8) {
        self.emit(Self::vx_form(vt.hw(), uimm & 3, vb.hw(), 652));
    }
    #[inline]
    pub(crate) fn vspltisw(&mut self, vt: Vr, simm: i8) {
        self.emit(Self::vx_form(vt.hw(), simm.cast_unsigned() & 31, 0, 908));
    }
    #[inline]
    pub(crate) fn vupkhsb(&mut self, vt: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), 0, vb.hw(), 526));
    }
    #[inline]
    pub(crate) fn vupklsb(&mut self, vt: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), 0, vb.hw(), 654));
    }
    #[inline]
    pub(crate) fn vupkhsh(&mut self, vt: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), 0, vb.hw(), 590));
    }
    #[inline]
    pub(crate) fn vupklsh(&mut self, vt: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), 0, vb.hw(), 718));
    }
    /// Vector merge high/low (`vmrgh*`/`vmrgl*`, big-endian interleave for zero-extension widening).
    #[inline]
    pub(crate) fn vmrghb(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 12));
    }
    #[inline]
    pub(crate) fn vmrghh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 76));
    }
    #[inline]
    pub(crate) fn vmrghw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 140));
    }
    #[inline]
    pub(crate) fn vmrglb(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 268));
    }
    #[inline]
    pub(crate) fn vmrglh(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 332));
    }
    #[inline]
    pub(crate) fn vmrglw(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 396));
    }
    /// Signed-input saturating packs matching CLIF `unarrow` (`vpkshus`/`vpkswus`) and `snarrow`
    /// (`vpkshss`/`vpkswss`).
    #[inline]
    pub(crate) fn vpkshus(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 270));
    }
    #[inline]
    pub(crate) fn vpkswus(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 334));
    }
    #[inline]
    pub(crate) fn vpkshss(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 398));
    }
    #[inline]
    pub(crate) fn vpkswss(&mut self, vt: Vr, va: Vr, vb: Vr) {
        self.emit(Self::vx_form(vt.hw(), va.hw(), vb.hw(), 462));
    }
}

/// Verifies that a 32-bit big-endian PowerPC instruction word is strictly legal on
/// Power ISA 2.02 + VMX/AltiVec (PowerPC 970 / Cell Broadband Engine PPE).
///
/// Specifically rejects Power7/Power8/Power9/Power10 instructions (`isel`, `popcntw`, `popcntd`,
/// `ldbrx`, `stdbrx`, `cmpb`, `bpermd`, `fcfids`, `fcfidu`, `fctiduz`, VSX opcodes 57/60/61).
#[must_use]
pub fn is_strict_isa_202_or_vmx(word: u32) -> bool {
    let op = word >> 26;
    match op {
        // Primary opcodes legal in ISA 2.02 + VMX:
        4
        | 7
        | 8
        | 10..=12
        | 14..=16
        | 18..=21
        | 23..=30
        | 32
        | 34
        | 36
        | 38
        | 40
        | 42
        | 44
        | 48
        | 50
        | 52
        | 54
        | 58
        | 62 => true,
        31 => {
            let xo10 = (word >> 1) & 0x3FF;
            let xo5 = (word >> 1) & 0x1F;
            // Reject known Power5+/Power7+/Power8+ extended opcodes under primary 31:
            //   xo5 == 15 -> isel (all BC=0..31 encodings, Power7 / Book E)
            //   122 = popcntb (Power5/Cell, absent on 970!)
            //   252 = bpermd (Power7)
            //   378 = popcntw (Power7)
            //   506 = popcntd (Power7)
            //   508 = cmpb (Power6)
            //   532 = ldbrx (Power7)
            //   660 = stdbrx (Power7)
            xo5 != 15 && !matches!(xo10, 122 | 252 | 378 | 506 | 508 | 532 | 660)
        }
        59 => {
            let xo10 = (word >> 1) & 0x3FF;
            // Reject Power7+ single-precision int-to-FP conversions (`fcfids`=846, `fcfidus`=974).
            !matches!(xo10, 846 | 974)
        }
        63 => {
            let xo10 = (word >> 1) & 0x3FF;
            // Reject Power7+ FP instructions (`fcfidu`=974, `fctidu`=942, `fctiduz`=943,
            // `fctiwu`=142, `fctiwuz`=143).
            !matches!(xo10, 142 | 143 | 942 | 943 | 974)
        }
        // Reject VSX (57, 60, 61) and unknown opcodes.
        _ => false,
    }
}
