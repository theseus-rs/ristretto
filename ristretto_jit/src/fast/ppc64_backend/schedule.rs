//! Cell Broadband Engine PPE in-order dual-issue instruction scheduler and static cycle/stall
//! analyzer.
//!
//! The `PlayStation` 3's Cell PPE (`PowerPC` 970-derived, Power ISA 2.02 + VMX) is a **2-wide
//! in-order** core with a 23-stage pipeline, 32 KiB L1I, 32 KiB L1D, and 512 KiB L2:
//!
//! - **Integer ALU**: 2-cycle latency (dual-issueable with load/store, branch, or FP/VMX)
//! - **Integer Load (L1D hit)**: 4-cycle load-to-use latency
//! - **Integer Multiply**: 7-cycle latency; **Divide**: ~36-cycle non-pipelined
//! - **Floating-Point**: 6-cycle latency (`fadd`/`fmul`/`fmadd`); **FP Div/Sqrt**: ~32 cycles
//! - **VMX/`AltiVec`**: 2–6 cycle latency on the dedicated VMX unit
//! - **Load-Hit-Store (LHS)**: ~40-cycle pipeline flush if a load hits the same address as an
//!   in-flight store in the store queue
//! - **Branch misprediction**: ~23 cycles; indirect `bctr` mispredicts heavily unless predicted
//!
//! This module provides:
//! 1. [`schedule_straight_line_run`]: A safe post-regalloc basic-block peephole scheduler that
//!    lifts independent instructions into load-to-use shadow slots and separates potential LHS
//!    pairs within single straight-line runs between scheduling barriers.
//! 2. [`analyze_ppe_machine_code`]: A static Cell PPE cycle/stall estimator over emitted
//!    big-endian `PowerPC64` machine code bytes, used both in unit tests and in the PS3 pre-hardware
//!    JPC DOOM performance modeler.

#![expect(
    clippy::indexing_slicing,
    reason = "instruction scheduler and PPE decoder index fixed 32-register arrays and validated run spans"
)]

use super::vcode::{Ppc64Inst, Ppc64VCode};
use regalloc2::{Inst, Output};

/// Execution pipeline unit on Cell PPE (for dual-issue pairing & latency estimation).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PpeUnit {
    /// Fixed-point unit (FXU): integer ALU, shifts, compares.
    Fxu,
    /// Load/store unit (LSU): loads, stores, cache ops.
    Lsu,
    /// Floating-point unit (FPU): scalar F32/F64.
    Fpu,
    /// Vector/Media unit (VXU / VMX / `AltiVec`).
    Vxu,
    /// Branch unit (BRU): branches, CR ops, SPRs.
    Bru,
}

/// Static Cell PPE microarchitecture summary for one compiled function.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PpeFuncStats {
    /// Total 32-bit PowerPC instructions emitted (code section, excluding data pools).
    pub instruction_count: usize,
    /// Total machine-code byte size (including inline constant pools & jump tables).
    pub code_bytes: usize,
    /// Estimated Cell PPE cycles for one straight-line pass across all blocks (dual-issue model).
    pub estimated_cycles: u64,
    /// Number of load-to-use stall cycles detected in the emitted machine code.
    pub load_use_stall_cycles: u64,
    /// Number of potential Load-Hit-Store (LHS) hazards detected (same base + offset store->load).
    pub lhs_hazards: usize,
    /// Number of conditional branches (`bc`).
    pub cond_branches: usize,
    /// Number of indirect branches (`bctr`/`bctrl`).
    pub indirect_branches: usize,
    /// Number of hardware byte-reversed little-endian ops (`lhbrx`/`lwbrx`/`sthbrx`/`stwbrx`).
    pub byte_reversed_mem_ops: usize,
    /// Number of VMX/AltiVec 128-bit vector instructions emitted.
    pub vmx_ops: usize,
    /// Number of `regalloc2` stack spill slots allocated.
    pub spill_slots: usize,
}

/// Estimated Cell PPE latency (in cycles) for a virtual [`Ppc64Inst`].
fn vcode_latency(inst: &Ppc64Inst) -> u8 {
    match inst {
        Ppc64Inst::Load { .. }
        | Ppc64Inst::LoadIndexed { .. }
        | Ppc64Inst::StackLoad { .. }
        | Ppc64Inst::VecBin { .. }
        | Ppc64Inst::VecShift { .. }
        | Ppc64Inst::VecFma { .. }
        | Ppc64Inst::VecUn { .. }
        | Ppc64Inst::VecBitselect => 4,
        Ppc64Inst::FpBin { .. } | Ppc64Inst::FpFma { .. } | Ppc64Inst::FpUn { .. } => 6,
        Ppc64Inst::AluBin { op } => match op {
            super::vcode::AluBinOp::Mul32
            | super::vcode::AluBinOp::Mul64
            | super::vcode::AluBinOp::Smulhi32
            | super::vcode::AluBinOp::Smulhi64
            | super::vcode::AluBinOp::Umulhi32
            | super::vcode::AluBinOp::Umulhi64 => 7,
            super::vcode::AluBinOp::Sdiv32
            | super::vcode::AluBinOp::Sdiv64
            | super::vcode::AluBinOp::Udiv32
            | super::vcode::AluBinOp::Udiv64
            | super::vcode::AluBinOp::Srem32
            | super::vcode::AluBinOp::Srem64
            | super::vcode::AluBinOp::Urem32
            | super::vcode::AluBinOp::Urem64 => 32,
            _ => 2,
        },
        _ => 2,
    }
}

/// Returns `true` if `inst` writes to memory (must preserve relative order with loads/stores).
fn writes_memory(inst: &Ppc64Inst) -> bool {
    matches!(
        inst,
        Ppc64Inst::Store { .. }
            | Ppc64Inst::StoreIndexed { .. }
            | Ppc64Inst::StackStore { .. }
            | Ppc64Inst::AtomicStore { .. }
            | Ppc64Inst::AtomicCas { .. }
            | Ppc64Inst::AtomicRmw { .. }
            | Ppc64Inst::StoreOutgoingStackArg { .. }
    )
}

/// Returns `true` if `inst` reads from memory.
fn reads_memory(inst: &Ppc64Inst) -> bool {
    matches!(
        inst,
        Ppc64Inst::Load { .. }
            | Ppc64Inst::LoadIndexed { .. }
            | Ppc64Inst::StackLoad { .. }
            | Ppc64Inst::AtomicLoad { .. }
            | Ppc64Inst::AtomicCas { .. }
            | Ppc64Inst::AtomicRmw { .. }
            | Ppc64Inst::IncomingStackArg { .. }
    )
}

/// Extracts physical register read/write bitmasks (`(gpr_r, gpr_w, fpr_r, fpr_w, vr_r, vr_w)`)
/// for a post-regalloc instruction so the scheduler strictly preserves RAW/WAR/WAW dependencies.
fn reg_masks(vcode: &Ppc64VCode, output: &Output, inst: Inst) -> (u32, u32, u32, u32, u32, u32) {
    let ops = vcode.operands_of(inst);
    let allocs = output.inst_allocs(inst);
    let mut gr = 0u32;
    let mut gw = 0u32;
    let mut fr = 0u32;
    let mut fw = 0u32;
    let mut vr = 0u32;
    let mut vw = 0u32;
    for (&op, &alloc) in ops.iter().zip(allocs.iter()) {
        if let Some(preg) = alloc.as_reg() {
            let bit = 1u32 << (preg.hw_enc() & 31);
            let is_def = matches!(op.kind(), regalloc2::OperandKind::Def);
            match preg.class() {
                regalloc2::RegClass::Int => {
                    if is_def {
                        gw |= bit;
                    } else {
                        gr |= bit;
                    }
                }
                regalloc2::RegClass::Float => {
                    if is_def {
                        fw |= bit;
                    } else {
                        fr |= bit;
                    }
                }
                regalloc2::RegClass::Vector => {
                    if is_def {
                        vw |= bit;
                    } else {
                        vr |= bit;
                    }
                }
            }
        }
    }
    (gr, gw, fr, fw, vr, vw)
}

/// Checks whether two instructions have a register or memory hazard that prevents swapping them.
fn has_dependency(vcode: &Ppc64VCode, output: &Output, earlier: Inst, later: Inst) -> bool {
    let e_inst = &vcode.insts[earlier.index()];
    let l_inst = &vcode.insts[later.index()];
    if e_inst.is_scheduling_barrier() || l_inst.is_scheduling_barrier() {
        return true;
    }
    // Preserve memory ordering across any store vs load/store pair.
    if (writes_memory(e_inst) && (reads_memory(l_inst) || writes_memory(l_inst)))
        || (reads_memory(e_inst) && writes_memory(l_inst))
    {
        return true;
    }
    let (gr1, gw1, fr1, fw1, vr1, vw1) = reg_masks(vcode, output, earlier);
    let (gr2, gw2, fr2, fw2, vr2, vw2) = reg_masks(vcode, output, later);
    // RAW, WAR, WAW across GPR/FPR/VMX.
    (gw1 & (gr2 | gw2)) != 0
        || (gr1 & gw2) != 0
        || (fw1 & (fr2 | fw2)) != 0
        || (fr1 & fw2) != 0
        || (vw1 & (vr2 | vw2)) != 0
        || (vr1 & vw2) != 0
}

/// Reorders a straight-line run of post-regalloc instructions (with no intervening `regalloc2`
/// edits or scheduling barriers) to hide Cell PPE load-to-use (4-cycle) and FP (6-cycle)
/// latencies without violating any register or memory dependency.
pub(crate) fn schedule_straight_line_run(vcode: &Ppc64VCode, output: &Output, run: &mut [Inst]) {
    let n = run.len();
    if n < 3 {
        return;
    }
    // Bounded O(N * W) greedy lookahead (window W = 8 keeps JIT compile time negligible).
    let mut i = 0usize;
    while i + 2 < n {
        let cur = run[i];
        let cur_op = &vcode.insts[cur.index()];
        let next_op = &vcode.insts[run[i + 1].index()];
        let lat = vcode_latency(cur_op);
        let is_store_load_hazard = writes_memory(cur_op) && reads_memory(next_op);
        if (lat >= 4 && has_dependency(vcode, output, cur, run[i + 1])) || is_store_load_hazard {
            // Look ahead up to 8 instructions for an independent instruction to fill the delay
            // slot or separate a potential 40-cycle Cell PPE Load-Hit-Store pair.
            let limit = (i + 9).min(n);
            for cand in (i + 2)..limit {
                let cand_inst = run[cand];
                if is_store_load_hazard && reads_memory(&vcode.insts[cand_inst.index()]) {
                    continue;
                }
                let mut can_lift = !has_dependency(vcode, output, cur, cand_inst);
                if can_lift {
                    for &between in &run[(i + 1)..cand] {
                        if has_dependency(vcode, output, between, cand_inst) {
                            can_lift = false;
                            break;
                        }
                    }
                }
                if can_lift {
                    // Rotate `run[cand]` down to `run[i + 1]`.
                    run[(i + 1)..=cand].rotate_right(1);
                    break;
                }
            }
        }
        i += 1;
    }
}

/// Decodes a single 32-bit big-endian PowerPC ISA 2.02 + VMX instruction word into its Cell PPE
/// execution unit, latency, GPR/FPR/VMX read/write masks, and memory hazard tags.
#[expect(
    clippy::struct_excessive_bools,
    reason = "models independent hardware instruction classification flags for the Cell PPE decoder"
)]
struct DecodedPpeOp {
    unit: PpeUnit,
    latency: u64,
    gpr_read: u32,
    gpr_write: u32,
    is_load: bool,
    is_store: bool,
    is_byte_reversed_mem: bool,
    is_cond_branch: bool,
    is_indirect_branch: bool,
    is_vmx: bool,
    /// Extra serializing stall cycles charged directly on Cell PPE (`sync`, `lwsync`, `isync`, full `mfcr`).
    serial_stall: u64,
    /// `(base_reg, disp)` for simple D/DS-form memory ops to detect same-address LHS hazards.
    mem_addr: Option<(u8, i16)>,
}

#[expect(
    clippy::too_many_lines,
    reason = "decodes all primary Power ISA 2.02 + VMX opcode classes for Cell PPE modeling"
)]
fn decode_ppe_word(word: u32) -> DecodedPpeOp {
    let op = word >> 26;
    let rt = ((word >> 21) & 31) as u8;
    let ra = ((word >> 16) & 31) as u8;
    let rb = ((word >> 11) & 31) as u8;
    let d = ((word & 0xFFFF) as u16).cast_signed();
    let ds = ((word & 0xFFFC) as u16).cast_signed();
    let bit = |r: u8| 1u32 << r;
    let bit_nz = |r: u8| if r == 0 { 0 } else { 1u32 << r };

    let mut out = DecodedPpeOp {
        unit: PpeUnit::Fxu,
        latency: 2,
        gpr_read: 0,
        gpr_write: 0,
        is_load: false,
        is_store: false,
        is_byte_reversed_mem: false,
        is_cond_branch: false,
        is_indirect_branch: false,
        is_vmx: false,
        serial_stall: 0,
        mem_addr: None,
    };

    match op {
        // VMX / AltiVec primary opcode 4
        4 => {
            out.unit = PpeUnit::Vxu;
            out.latency = 4;
            out.is_vmx = true;
        }
        // `mulli`
        7 => {
            out.latency = 7;
            out.gpr_read = bit(ra);
            out.gpr_write = bit(rt);
        }
        // `subfic`, `addic`, `addi`, `addis`
        8 | 12 | 14 | 15 => {
            out.latency = 2;
            out.gpr_read = if op == 14 || op == 15 {
                bit_nz(ra)
            } else {
                bit(ra)
            };
            out.gpr_write = bit(rt);
        }
        // `cmpli`, `cmpi`
        10 | 11 => {
            out.latency = 2;
            out.gpr_read = bit(ra);
        }
        // `bc`
        16 => {
            out.unit = PpeUnit::Bru;
            out.latency = 1;
            out.is_cond_branch = true;
        }
        // `b` / `bl`
        18 => {
            out.unit = PpeUnit::Bru;
            out.latency = 1;
        }
        // `bclr`/`bcctr`/`isync`
        19 => {
            out.unit = PpeUnit::Bru;
            out.latency = 1;
            let xo = (word >> 1) & 0x3FF;
            if xo == 528 {
                out.is_indirect_branch = true;
            } else if xo == 150 {
                // `isync` flushes Cell PPE's instruction fetch pipeline (~14 cycles).
                out.serial_stall = 14;
            }
        }
        // Rotate/mask (`rlwimi`, `rlwinm`, `rlwnm`, `rld*`)
        20 | 21 | 23 | 30 => {
            out.latency = 2;
            out.gpr_read = bit(rt) | if op == 23 { bit(rb) } else { 0 };
            out.gpr_write = bit(ra);
        }
        // Logical immediates (`ori`, `oris`, `xori`, `xoris`, `andi.`, `andis.`)
        24..=29 => {
            out.latency = 2;
            if word != 0x6000_0000 {
                out.gpr_read = bit(rt);
                out.gpr_write = bit(ra);
            }
        }
        // Primary 31: ALU, indexed loads/stores, byte-reversed loads/stores, VMX lvx/stvx, atomics
        31 => {
            let xo10 = (word >> 1) & 0x3FF;
            let xo9 = (word >> 1) & 0x1FF;
            match xo10 {
                // `lhbrx`=790, `lwbrx`=534
                534 | 790 => {
                    out.unit = PpeUnit::Lsu;
                    out.latency = 4;
                    out.is_load = true;
                    out.is_byte_reversed_mem = true;
                    out.gpr_read = bit_nz(ra) | bit(rb);
                    out.gpr_write = bit(rt);
                }
                // `sthbrx`=918, `stwbrx`=662
                662 | 918 => {
                    out.unit = PpeUnit::Lsu;
                    out.latency = 2;
                    out.is_store = true;
                    out.is_byte_reversed_mem = true;
                    out.gpr_read = bit(rt) | bit_nz(ra) | bit(rb);
                }
                // `lvx`=103, `lvsl`=6
                6 | 103 => {
                    out.unit = PpeUnit::Lsu;
                    out.latency = 5;
                    out.is_load = true;
                    out.is_vmx = true;
                    out.gpr_read = bit_nz(ra) | bit(rb);
                }
                // `stvx`=231
                231 => {
                    out.unit = PpeUnit::Lsu;
                    out.latency = 2;
                    out.is_store = true;
                    out.is_vmx = true;
                    out.gpr_read = bit_nz(ra) | bit(rb);
                }
                // `lwarx`=20, `ldarx`=84, `ldx`=21, `lwzx`=23, `lbzx`=87, `lhzx`=279, `lwax`=341, `lhax`=343
                20 | 21 | 23 | 84 | 87 | 279 | 341 | 343 => {
                    out.unit = PpeUnit::Lsu;
                    out.latency = if xo10 == 20 || xo10 == 84 { 12 } else { 4 };
                    out.is_load = true;
                    out.gpr_read = bit_nz(ra) | bit(rb);
                    out.gpr_write = bit(rt);
                }
                // `stdx`=149, `stwcx.`=150, `stwx`=151, `stdux`=181, `stdcx.`=214, `stbx`=215, `sthx`=407
                149 | 150 | 151 | 181 | 214 | 215 | 407 => {
                    out.unit = PpeUnit::Lsu;
                    out.latency = if xo10 == 150 || xo10 == 214 { 12 } else { 2 };
                    out.is_store = true;
                    out.gpr_read = bit(rt) | bit_nz(ra) | bit(rb);
                }
                // `sync` (L=0: ~24-cycle full barrier) / `lwsync` (L=1: ~6-cycle lightweight sync)
                598 => {
                    out.unit = PpeUnit::Lsu;
                    let is_lwsync = ((word >> 21) & 3) == 1;
                    out.latency = if is_lwsync { 6 } else { 24 };
                    out.serial_stall = out.latency;
                }
                // `mfcr` (full CR serializing ~12 cycles) vs `mfocrf` (bit 20=1, 2-cycle FXU) / `mflr`
                19 => {
                    let is_mfocrf = ((word >> 20) & 1) != 0;
                    out.latency = if is_mfocrf { 2 } else { 12 };
                    if !is_mfocrf {
                        out.serial_stall = 10;
                    }
                    out.gpr_write = bit(rt);
                }
                339 => {
                    out.latency = 4;
                    out.gpr_write = bit(rt);
                }
                // `mtlr`/`mtctr`/`mtcrf`
                144 | 467 => {
                    out.unit = PpeUnit::Bru;
                    out.latency = 4;
                    out.gpr_read = bit(rt);
                }
                // `cmp`/`cmpl`
                0 | 32 => {
                    out.latency = 2;
                    out.gpr_read = bit(ra) | bit(rb);
                }
                // Logical & shift X-form (rs in bits 21..25, ra = dst)
                24 | 26 | 27 | 28 | 58 | 60 | 124 | 316 | 444 | 536 | 539 | 792 | 794 | 824
                | 922 | 954 | 986 => {
                    out.latency = 2;
                    out.gpr_read = bit(rt) | bit(rb);
                    out.gpr_write = bit(ra);
                }
                _ => match xo9 {
                    // `mulhdu`=9, `mulhwu`=11, `mulhd`=73, `mulhw`=75, `mulld`=233, `mullw`=235
                    9 | 11 | 73 | 75 | 233 | 235 => {
                        out.latency = 7;
                        out.gpr_read = bit(ra) | bit(rb);
                        out.gpr_write = bit(rt);
                    }
                    // `divdu`=457, `divwu`=459, `divd`=489, `divw`=491
                    457 | 459 | 489 | 491 => {
                        out.latency = 36;
                        out.gpr_read = bit(ra) | bit(rb);
                        out.gpr_write = bit(rt);
                    }
                    // `add`, `subf`, `subfc`, `subfe`, `neg`
                    _ => {
                        out.latency = 2;
                        out.gpr_read = bit(ra) | bit(rb);
                        out.gpr_write = bit(rt);
                    }
                },
            }
        }
        // D-form loads: `lwz`=32, `lbz`=34, `lhz`=40, `lha`=42
        32 | 34 | 40 | 42 => {
            out.unit = PpeUnit::Lsu;
            out.latency = 4;
            out.is_load = true;
            out.gpr_read = bit_nz(ra);
            out.gpr_write = bit(rt);
            out.mem_addr = Some((ra, d));
        }
        // DS-form loads: `ld`/`lwa`=58
        58 => {
            out.unit = PpeUnit::Lsu;
            out.latency = 4;
            out.is_load = true;
            out.gpr_read = bit_nz(ra);
            out.gpr_write = bit(rt);
            out.mem_addr = Some((ra, ds));
        }
        // D-form stores: `stw`=36, `stb`=38, `sth`=44
        36 | 38 | 44 => {
            out.unit = PpeUnit::Lsu;
            out.latency = 2;
            out.is_store = true;
            out.gpr_read = bit(rt) | bit_nz(ra);
            out.mem_addr = Some((ra, d));
        }
        // DS-form stores: `std`/`stdu`=62
        62 => {
            out.unit = PpeUnit::Lsu;
            out.latency = 2;
            out.is_store = true;
            out.gpr_read = bit(rt) | bit_nz(ra);
            if (word & 3) == 1 {
                out.gpr_write = bit(ra);
            }
            out.mem_addr = Some((ra, ds));
        }
        // FP loads: `lfs`=48, `lfd`=50
        48 | 50 => {
            out.unit = PpeUnit::Lsu;
            out.latency = 6;
            out.is_load = true;
            out.gpr_read = bit_nz(ra);
            out.mem_addr = Some((ra, d));
        }
        // FP stores: `stfs`=52, `stfd`=54
        52 | 54 => {
            out.unit = PpeUnit::Lsu;
            out.latency = 2;
            out.is_store = true;
            out.gpr_read = bit_nz(ra);
            out.mem_addr = Some((ra, d));
        }
        // FP arithmetic (59 = single, 63 = double)
        59 | 63 => {
            out.unit = PpeUnit::Fpu;
            let xo5 = (word >> 1) & 31;
            out.latency = if xo5 == 18 || xo5 == 22 { 32 } else { 6 };
        }
        _ => {}
    }

    out
}

/// Analyzes emitted big-endian `PowerPC64` machine code under a Cell PPE 2-wide in-order model.
///
/// Accounts for load-to-use stalls, 40-cycle Load-Hit-Store flushes, barrier stalls, and dual-issue
/// pairing across FXU/LSU/FPU/VXU/BRU. `code_len` specifies the byte length of the executable
/// instruction prefix (excluding trailing constant pools or jump-table data).
#[must_use]
pub fn analyze_ppe_machine_code(
    code_bytes: &[u8],
    code_len: usize,
    spill_slots: usize,
) -> PpeFuncStats {
    let inst_bytes = code_len.min(code_bytes.len()) & !3;
    let mut stats = PpeFuncStats {
        instruction_count: inst_bytes / 4,
        code_bytes: code_bytes.len(),
        spill_slots,
        ..PpeFuncStats::default()
    };
    if inst_bytes == 0 {
        return stats;
    }

    let mut cycle = 0u64;
    let mut gpr_ready = [0u64; 32];
    let mut gpr_from_load = [false; 32];
    let mut prev_unit: Option<PpeUnit> = None;
    let mut issued_in_cycle = 0u8;
    // Track recent 6 stores `(base_reg, disp, cycle)` for 40-cycle Cell PPE LHS detection.
    let mut recent_stores: [(u8, i16, u64); 6] = [(255, 0, 0); 6];
    let mut store_cursor = 0usize;

    let (chunks, _) = code_bytes[..inst_bytes].as_chunks::<4>();
    for chunk in chunks {
        let word = u32::from_be_bytes(*chunk);
        let op = decode_ppe_word(word);

        if op.is_byte_reversed_mem {
            stats.byte_reversed_mem_ops += 1;
        }
        if op.is_cond_branch {
            stats.cond_branches += 1;
        }
        if op.is_indirect_branch {
            stats.indirect_branches += 1;
        }
        if op.is_vmx {
            stats.vmx_ops += 1;
        }

        // Compute earliest ready cycle from GPR dependencies.
        let mut ready = cycle;
        let mut load_stall = 0u64;
        let mut mask = op.gpr_read;
        while mask != 0 {
            let r = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if gpr_ready[r] > ready {
                if gpr_from_load[r] {
                    load_stall = load_stall.max(gpr_ready[r] - cycle);
                }
                ready = gpr_ready[r];
            }
        }
        if load_stall > 0 {
            stats.load_use_stall_cycles += load_stall;
        }

        // Detect Load-Hit-Store (same base + disp within 16 cycles of prior store).
        if op.is_load
            && let Some((base, disp)) = op.mem_addr
        {
            for &(s_base, s_disp, s_cyc) in &recent_stores {
                if s_base == base && s_disp == disp && ready.saturating_sub(s_cyc) < 16 {
                    stats.lhs_hazards += 1;
                    ready = ready.max(s_cyc + 40);
                    break;
                }
            }
        }

        // Dual-issue check: Cell PPE can co-issue 2 instructions per cycle if they target
        // distinct pipes (e.g. FXU+LSU, FXU+BRU, LSU+FPU, FXU+VXU) and no stall occurred.
        if op.serial_stall > 0 {
            cycle = ready.max(cycle) + op.serial_stall;
            issued_in_cycle = 2;
        } else if ready > cycle {
            cycle = ready;
            issued_in_cycle = 1;
        } else if issued_in_cycle == 1 && prev_unit != Some(op.unit) {
            issued_in_cycle = 2;
        } else {
            cycle += 1;
            issued_in_cycle = 1;
        }
        prev_unit = Some(op.unit);

        if op.is_store
            && let Some((base, disp)) = op.mem_addr
        {
            recent_stores[store_cursor] = (base, disp, cycle);
            store_cursor = (store_cursor + 1) % recent_stores.len();
        }

        let finish = cycle + op.latency;
        let mut wmask = op.gpr_write;
        while wmask != 0 {
            let r = wmask.trailing_zeros() as usize;
            wmask &= wmask - 1;
            gpr_ready[r] = finish;
            gpr_from_load[r] = op.is_load;
        }
    }

    stats.estimated_cycles = cycle + 1;
    stats
}
