//! `PlayStation` 2 Emotion Engine (R5900) 2-wide in-order dual-issue scheduler, branch delay-slot
//! filler, short-loop errata verifier, and static cycle/L1I cache performance model.
//!
//! Models the Toshiba/Sony R5900 Emotion Engine microarchitecture:
//! - **2-wide in-order dual-issue**: `ALU0` + `ALU1` (independent integer ALU ops dual-issue),
//!   `LSU` (loads/stores pair with `ALU0`), `BRU` (branches pair with `ALU0`), `MAC` (`mult`/`div`).
//! - **Load-use latency**: 2 cycles (`lw`/`lh`/`lb` -> consumer).
//! - **Cache hierarchy**: 16 KiB 2-way L1I, 8 KiB 2-way L1D, **no L2 cache** (16 KiB SPR only).
//! - **R5900 short-loop erratum**: backward conditional branches of `<= 5` instructions without an
//!   intervening branch/jump can corrupt the BTAC on real PS2 silicon.

#![expect(
    clippy::cast_possible_wrap,
    clippy::indexing_slicing,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    reason = "instruction scheduler and decoder operate on bounded word slices and instruction flags"
)]

use super::encode::is_strict_r5900_insn;

/// Execution pipeline unit on the `PlayStation` 2 R5900 Emotion Engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EeUnit {
    Alu,
    Lsu,
    Bru,
    Mac,
    Sync,
}

/// Static `PlayStation` 2 R5900 microarchitecture metrics for a compiled function.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EeFuncStats {
    pub total_insns: usize,
    pub code_bytes: usize,
    pub est_cycles: usize,
    pub dual_issued_pairs: usize,
    pub load_use_stalls: usize,
    pub filled_delay_slots: usize,
    pub nop_delay_slots: usize,
    pub sync_insns: usize,
    pub ll_sc_insns: usize,
    pub short_loop_hazards: usize,
    pub illegal_insns: usize,
}

#[derive(Clone, Copy)]
struct DecodedMips {
    unit: EeUnit,
    reads_mask: u32,
    writes_mask: u32,
    is_load: bool,
    is_store: bool,
    is_branch_or_jump: bool,
    is_barrier_or_side_effect: bool,
    reads_hi_lo: bool,
    writes_hi_lo: bool,
}

fn decode_mips(word: u32) -> DecodedMips {
    if word == 0 {
        return DecodedMips {
            unit: EeUnit::Alu,
            reads_mask: 0,
            writes_mask: 0,
            is_load: false,
            is_store: false,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: false,
            reads_hi_lo: false,
            writes_hi_lo: false,
        };
    }
    let op = (word >> 26) & 0x3F;
    let rs = (word >> 21) & 0x1F;
    let rt = (word >> 16) & 0x1F;
    let rd = (word >> 11) & 0x1F;
    let funct = word & 0x3F;
    let bit = |r: u32| if r == 0 { 0 } else { 1u32 << r };

    match op {
        0x00 => match funct {
            // Shifts by immediate: sll, srl, sra
            0x00 | 0x02 | 0x03 => DecodedMips {
                unit: EeUnit::Alu,
                reads_mask: bit(rt),
                writes_mask: bit(rd),
                is_load: false,
                is_store: false,
                is_branch_or_jump: false,
                is_barrier_or_side_effect: false,
                reads_hi_lo: false,
                writes_hi_lo: false,
            },
            // Variable shifts / ALU / movz / movn
            0x04 | 0x06 | 0x07 | 0x0A | 0x0B | 0x21 | 0x23..=0x27 | 0x2A | 0x2B => DecodedMips {
                unit: EeUnit::Alu,
                reads_mask: bit(rs)
                    | bit(rt)
                    | if matches!(funct, 0x0A | 0x0B) {
                        bit(rd)
                    } else {
                        0
                    },
                writes_mask: bit(rd),
                is_load: false,
                is_store: false,
                is_branch_or_jump: false,
                is_barrier_or_side_effect: false,
                reads_hi_lo: false,
                writes_hi_lo: false,
            },
            // jr / jalr
            0x08 | 0x09 => DecodedMips {
                unit: EeUnit::Bru,
                reads_mask: bit(rs),
                writes_mask: if funct == 0x09 { bit(rd) } else { 0 },
                is_load: false,
                is_store: false,
                is_branch_or_jump: true,
                is_barrier_or_side_effect: true,
                reads_hi_lo: false,
                writes_hi_lo: false,
            },
            // sync / teq / tne
            0x0F | 0x34 | 0x36 => DecodedMips {
                unit: EeUnit::Sync,
                reads_mask: if matches!(funct, 0x34 | 0x36) {
                    bit(rs) | bit(rt)
                } else {
                    0
                },
                writes_mask: 0,
                is_load: false,
                is_store: false,
                is_branch_or_jump: false,
                is_barrier_or_side_effect: true,
                reads_hi_lo: false,
                writes_hi_lo: false,
            },
            // mfhi / mflo
            0x10 | 0x12 => DecodedMips {
                unit: EeUnit::Mac,
                reads_mask: 0,
                writes_mask: bit(rd),
                is_load: false,
                is_store: false,
                is_branch_or_jump: false,
                is_barrier_or_side_effect: false,
                reads_hi_lo: true,
                writes_hi_lo: false,
            },
            // mult / multu / div / divu
            0x18..=0x1B => DecodedMips {
                unit: EeUnit::Mac,
                reads_mask: bit(rs) | bit(rt),
                writes_mask: 0,
                is_load: false,
                is_store: false,
                is_branch_or_jump: false,
                is_barrier_or_side_effect: false,
                reads_hi_lo: false,
                writes_hi_lo: true,
            },
            _ => DecodedMips {
                unit: EeUnit::Sync,
                reads_mask: u32::MAX,
                writes_mask: u32::MAX,
                is_load: false,
                is_store: false,
                is_branch_or_jump: false,
                is_barrier_or_side_effect: true,
                reads_hi_lo: true,
                writes_hi_lo: true,
            },
        },
        // REGIMM branches (bltz, bgez, bgezal)
        0x01 => DecodedMips {
            unit: EeUnit::Bru,
            reads_mask: bit(rs),
            writes_mask: if rt == 0x11 { bit(31) } else { 0 },
            is_load: false,
            is_store: false,
            is_branch_or_jump: true,
            is_barrier_or_side_effect: true,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // beq / bne / blez / bgtz
        0x04..=0x07 => DecodedMips {
            unit: EeUnit::Bru,
            reads_mask: bit(rs)
                | if matches!(op, 0x04 | 0x05) {
                    bit(rt)
                } else {
                    0
                },
            writes_mask: 0,
            is_load: false,
            is_store: false,
            is_branch_or_jump: true,
            is_barrier_or_side_effect: true,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // ALU immediates (addiu, slti, sltiu, andi, ori, xori, lui)
        0x09..=0x0F => DecodedMips {
            unit: EeUnit::Alu,
            reads_mask: if op == 0x0F { 0 } else { bit(rs) },
            writes_mask: bit(rt),
            is_load: false,
            is_store: false,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: false,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // Scalar loads (lb, lh, lw, lbu, lhu)
        0x20 | 0x21 | 0x23 | 0x24 | 0x25 => DecodedMips {
            unit: EeUnit::Lsu,
            reads_mask: bit(rs),
            writes_mask: bit(rt),
            is_load: true,
            is_store: false,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: false,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // Unaligned loads (lwl, lwr): read & merge into `rt`, keep adjacent as barrier.
        0x22 | 0x26 => DecodedMips {
            unit: EeUnit::Lsu,
            reads_mask: bit(rs) | bit(rt),
            writes_mask: bit(rt),
            is_load: true,
            is_store: false,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: true,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // Scalar stores (sb, sh, sw)
        0x28 | 0x29 | 0x2B => DecodedMips {
            unit: EeUnit::Lsu,
            reads_mask: bit(rs) | bit(rt),
            writes_mask: 0,
            is_load: false,
            is_store: true,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: false,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // Unaligned stores (swl, swr): keep adjacent as barrier.
        0x2A | 0x2E => DecodedMips {
            unit: EeUnit::Lsu,
            reads_mask: bit(rs) | bit(rt),
            writes_mask: 0,
            is_load: false,
            is_store: true,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: true,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        // ll / sc
        0x30 | 0x38 => DecodedMips {
            unit: EeUnit::Sync,
            reads_mask: bit(rs) | if op == 0x38 { bit(rt) } else { 0 },
            writes_mask: bit(rt),
            is_load: op == 0x30,
            is_store: op == 0x38,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: true,
            reads_hi_lo: false,
            writes_hi_lo: false,
        },
        _ => DecodedMips {
            unit: EeUnit::Sync,
            reads_mask: u32::MAX,
            writes_mask: u32::MAX,
            is_load: false,
            is_store: false,
            is_branch_or_jump: false,
            is_barrier_or_side_effect: true,
            reads_hi_lo: true,
            writes_hi_lo: true,
        },
    }
}

/// Returns `true` if `prev` can be safely hoisted into the delay slot of `branch` (swapping
/// `[prev, branch, nop]` -> `[branch, prev]`), saving 1 cycle and 4 bytes of L1I cache.
pub(crate) fn can_fill_delay_slot(prev_word: u32, branch_word: u32) -> bool {
    if prev_word == 0 {
        return false;
    }
    let prev = decode_mips(prev_word);
    let br = decode_mips(branch_word);
    if !br.is_branch_or_jump
        || prev.is_branch_or_jump
        || prev.is_barrier_or_side_effect
        || prev.is_load
        || prev.is_store
    {
        return false;
    }
    // Never move an instruction that defines a register read or written by the branch (`jalr`/`bal`).
    if (prev.writes_mask & (br.reads_mask | br.writes_mask)) != 0 {
        return false;
    }
    if (prev.reads_mask & br.writes_mask) != 0 {
        return false;
    }
    // Never hoist an instruction modifying `$sp` into a `jr $ra` or `jalr` delay slot where it
    // could race with stack accesses, unless it's the standard epilogue `addiu $sp, $sp, frame`.
    let sp_bit = 1u32 << 29;
    let is_jr_ra = branch_word == 0x03E0_0008;
    (prev.writes_mask & sp_bit) == 0 || is_jr_ra
}

/// Performs local R5900 dual-issue list scheduling over a straight-line run of MIPS instructions
/// (no internal branches, labels, relocations, or barriers), separating loads from consumers to
/// hide R5900's 2-cycle load-use latency and pairing `ALU` + `LSU` instructions.
pub(crate) fn schedule_straight_line_run(words: &mut [u32]) {
    let n = words.len();
    if !(3..=64).contains(&n) {
        return;
    }
    let dec: Vec<DecodedMips> = words.iter().map(|&w| decode_mips(w)).collect();
    if dec
        .iter()
        .any(|d| d.is_branch_or_jump || d.is_barrier_or_side_effect)
    {
        return;
    }

    // Build exact DAG dependency bitmasks (up to 64 instructions).
    let mut deps = [0u64; 64];
    for j in 0..n {
        let dj = dec[j];
        for (i, &di) in dec.iter().enumerate().take(j) {
            let reg_haz = (di.writes_mask & dj.reads_mask) != 0
                || (di.reads_mask & dj.writes_mask) != 0
                || (di.writes_mask & dj.writes_mask) != 0;
            let hilo_haz = (di.writes_hi_lo && (dj.reads_hi_lo || dj.writes_hi_lo))
                || (di.reads_hi_lo && dj.writes_hi_lo);
            // Preserve conservative memory order between stores and any load/store.
            let mem_haz =
                (di.is_store && (dj.is_load || dj.is_store)) || (di.is_load && dj.is_store);
            if reg_haz || hilo_haz || mem_haz {
                deps[j] |= 1u64 << i;
            }
        }
    }

    let mut scheduled = 0u64;
    let mut ready_cycle = [0usize; 64];
    let mut order = Vec::with_capacity(n);
    let mut cycle = 0usize;
    let mut last_unit: Option<EeUnit> = None;

    for _ in 0..n {
        let mut best: Option<(usize, usize)> = None; // (idx, score)
        for i in 0..n {
            if (scheduled & (1u64 << i)) != 0 || (deps[i] & !scheduled) != 0 {
                continue;
            }
            let stall = ready_cycle[i].saturating_sub(cycle);
            let can_pair = matches!(
                (last_unit, dec[i].unit),
                (Some(EeUnit::Alu), EeUnit::Alu | EeUnit::Lsu | EeUnit::Mac)
                    | (Some(EeUnit::Lsu), EeUnit::Alu)
            );
            let load_bonus = usize::from(dec[i].is_load);
            // Lower score is better: prioritize zero-stall, dual-issue pairing, early loads.
            let score = stall * 16 + usize::from(!can_pair) * 4 + (1 - load_bonus);
            if best.is_none_or(|(bi, bs)| (score, i) < (bs, bi)) {
                best = Some((i, score));
            }
        }
        let Some((pick, _)) = best else {
            return;
        };
        order.push(words[pick]);
        scheduled |= 1u64 << pick;
        let lat = if dec[pick].is_load {
            2
        } else if dec[pick].unit == EeUnit::Mac {
            4
        } else {
            1
        };
        let can_pair = matches!(
            (last_unit, dec[pick].unit),
            (Some(EeUnit::Alu), EeUnit::Alu | EeUnit::Lsu | EeUnit::Mac)
                | (Some(EeUnit::Lsu), EeUnit::Alu)
        );
        let min_c = if can_pair || last_unit.is_none() {
            cycle
        } else {
            cycle + 1
        };
        let issue_c = min_c.max(ready_cycle[pick]);
        let paired = can_pair && issue_c == cycle;
        if paired {
            last_unit = None;
            cycle = issue_c + 1;
        } else {
            last_unit = Some(dec[pick].unit);
            cycle = issue_c;
        }
        for k in (pick + 1)..n {
            if (deps[k] & (1u64 << pick)) != 0
                && ((dec[pick].writes_mask & dec[k].reads_mask) != 0
                    || (dec[pick].writes_hi_lo && dec[k].reads_hi_lo))
            {
                ready_cycle[k] = ready_cycle[k].max(issue_c + lat);
            }
        }
    }

    words.copy_from_slice(&order);
}

/// Analyzes emitted MIPS32 O32 LE machine code under the `PlayStation` 2 R5900 dual-issue model,
/// also auditing every instruction word for strict R5900 legality and short-loop hazards.
#[must_use]
pub fn analyze_ee_machine_code(code: &[u8], code_len: usize) -> EeFuncStats {
    let exec_len = code_len.min(code.len()) & !3;
    let total_insns = exec_len / 4;
    let mut stats = EeFuncStats {
        total_insns,
        code_bytes: code.len(),
        ..EeFuncStats::default()
    };
    if total_insns == 0 {
        return stats;
    }

    let mut words = Vec::with_capacity(total_insns);
    let (chunks, _) = code[..exec_len].as_chunks::<4>();
    for &chunk in chunks {
        words.push(u32::from_le_bytes(chunk));
    }

    let mut reg_ready = [0usize; 32];
    let mut cycle = 0usize;
    let mut prev_unit: Option<EeUnit> = None;

    for (idx, &word) in words.iter().enumerate() {
        if !is_strict_r5900_insn(word) {
            stats.illegal_insns += 1;
        }
        let op = (word >> 26) & 0x3F;
        let funct = word & 0x3F;
        if op == 0 && funct == 0x0F {
            stats.sync_insns += 1;
        } else if op == 0x30 || op == 0x38 {
            stats.ll_sc_insns += 1;
        }

        let d = decode_mips(word);

        // Audit delay slot after branches/jumps & R5900 short-loop erratum.
        if d.is_branch_or_jump {
            if let Some(&slot_word) = words.get(idx + 1) {
                if slot_word == 0 {
                    stats.nop_delay_slots += 1;
                } else {
                    stats.filled_delay_slots += 1;
                }
            }
            // Backward branch displacement check (R5900 BTAC short-loop erratum <= 5 insns,
            // including unconditional `b` which encodes as `beq $zero, $zero` opcode 0x04).
            let is_br = matches!(op, 0x01 | 0x04..=0x07);
            if is_br {
                let disp = u16::try_from(word & 0xFFFF).unwrap_or(0) as i16;
                if (-5..0).contains(&disp) {
                    stats.short_loop_hazards += 1;
                }
            }
        }

        // Compute RAW stall cycles for this instruction.
        let mut ready_at = cycle;
        let mut rmask = d.reads_mask;
        while rmask != 0 {
            let r = rmask.trailing_zeros() as usize;
            rmask &= rmask - 1;
            if reg_ready[r] > ready_at {
                ready_at = reg_ready[r];
            }
        }
        if ready_at > cycle {
            stats.load_use_stalls += ready_at - cycle;
            cycle = ready_at;
            prev_unit = None;
        }

        let can_dual = matches!(
            (prev_unit, d.unit),
            (
                Some(EeUnit::Alu),
                EeUnit::Alu | EeUnit::Lsu | EeUnit::Bru | EeUnit::Mac
            ) | (Some(EeUnit::Lsu), EeUnit::Alu)
        );
        if can_dual {
            stats.dual_issued_pairs += 1;
            prev_unit = None;
            cycle += 1;
        } else {
            let extra = match d.unit {
                EeUnit::Sync => {
                    if op == 0x30 || op == 0x38 {
                        // Kernel trap-emulated ll/sc cost on R5900 (~40 cycles)
                        40
                    } else {
                        6
                    }
                }
                _ => 0,
            };
            if extra > 0 {
                cycle += extra;
                prev_unit = None;
            } else {
                prev_unit = Some(d.unit);
                cycle += 1;
            }
        }

        let lat = if d.is_load {
            2
        } else if d.unit == EeUnit::Mac {
            4
        } else {
            1
        };
        let mut wmask = d.writes_mask;
        while wmask != 0 {
            let r = wmask.trailing_zeros() as usize;
            wmask &= wmask - 1;
            reg_ready[r] = cycle + lat - 1;
        }
    }

    stats.est_cycles = cycle;
    stats
}
