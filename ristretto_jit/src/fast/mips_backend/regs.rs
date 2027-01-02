//! MIPS32 O32 little-endian (PS2 R5900 compatible) register definitions and
//! [`regalloc2::MachineEnv`] configuration.
//!
//! Pure soft-float integer-only register model (`RegClass::Int` only — zero COP1/FPU emission,
//! avoiding R5900's non-IEEE-754 single-only FPU completely):
//!
//! - `$0` (`$zero`): hardwired zero
//! - `$1` (`$at`): reserved emitter scratch #1 (immediate materialization, large offsets, moves)
//! - `$2..$3` (`$v0..$v1`): preferred volatile return / scratch registers (`u64` in `($v0=lo, $v1=hi)`)
//! - `$4..$7` (`$a0..$a3`): preferred volatile O32 argument registers
//! - `$8..$15` (`$t0..$t7`): preferred volatile temporaries
//! - `$16..$23` (`$s0..$s7`): non-preferred callee-saved GPRs
//! - `$24` (`$t8`): reserved emitter scratch #2 (64-bit arithmetic/shift/address helper temp)
//! - `$25` (`$t9`): `regalloc2` integer scratch + SVR4 PIC indirect call register (`jalr $t9`)
//! - `$26..$27` (`$k0..$k1`): reserved kernel-only (never modified)
//! - `$28` (`$gp`): reserved global pointer (never modified)
//! - `$29` (`$sp`): stack pointer (8-byte aligned on O32)
//! - `$30` (`$s8`/`$fp`): non-preferred callee-saved GPR (fixed frames use `$sp`-relative addressing)
//! - `$31` (`$ra`): return address link register (saved on stack in non-leaf functions)

use regalloc2::{MachineEnv, PReg, PRegSet, RegClass};
use std::sync::OnceLock;

/// MIPS32 general-purpose register (`$0..=$31`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Gpr(pub(crate) u8);

impl Gpr {
    pub(crate) const ZERO: Self = Self(0);
    pub(crate) const AT: Self = Self(1);
    pub(crate) const V0: Self = Self(2);
    pub(crate) const V1: Self = Self(3);
    pub(crate) const A0: Self = Self(4);
    pub(crate) const A1: Self = Self(5);
    pub(crate) const A2: Self = Self(6);
    pub(crate) const A3: Self = Self(7);
    pub(crate) const T8: Self = Self(24);
    pub(crate) const T9: Self = Self(25);
    pub(crate) const SP: Self = Self(29);
    pub(crate) const FP: Self = Self(30);
    pub(crate) const RA: Self = Self(31);

    /// Hardware register encoding (`0..=31`).
    #[inline]
    pub(crate) const fn hw(self) -> u8 {
        self.0
    }

    /// Converts to a [`regalloc2::PReg`].
    #[inline]
    pub(crate) const fn preg(self) -> PReg {
        PReg::new(self.0 as usize, RegClass::Int)
    }

    /// Converts from a [`regalloc2::PReg`] of class [`RegClass::Int`].
    #[inline]
    pub(crate) fn from_preg(preg: PReg) -> Self {
        debug_assert_eq!(preg.class(), RegClass::Int);
        Self(u8::try_from(preg.hw_enc()).unwrap_or(0))
    }

    /// Returns `true` if this register is O32 callee-saved (`$s0..=$s7`, `$s8/$fp`).
    #[inline]
    pub(crate) const fn is_callee_saved(self) -> bool {
        (self.0 >= 16 && self.0 <= 23) || self.0 == 30
    }
}

/// MIPS32 O32 integer argument registers (`$a0..=$a3`).
pub(crate) const INT_ARG_REGS: [Gpr; 4] = [Gpr::A0, Gpr::A1, Gpr::A2, Gpr::A3];

/// Returns the cached [`regalloc2::MachineEnv`] for MIPS32 O32 soft-float (23 allocatable GPRs).
pub(crate) fn machine_env() -> &'static MachineEnv {
    static ENV: OnceLock<MachineEnv> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut pref_int = PRegSet::empty();
        // $v0..$v1, $a0..$a3, $t0..$t7 (14 volatile registers)
        for r in 2..=15u8 {
            pref_int.add(Gpr(r).preg());
        }
        let mut nonpref_int = PRegSet::empty();
        // $s0..$s7 and $s8/$fp (9 callee-saved registers)
        for r in 16..=23u8 {
            nonpref_int.add(Gpr(r).preg());
        }
        nonpref_int.add(Gpr::FP.preg());

        MachineEnv {
            preferred_regs_by_class: [pref_int, PRegSet::empty(), PRegSet::empty()],
            non_preferred_regs_by_class: [nonpref_int, PRegSet::empty(), PRegSet::empty()],
            scratch_by_class: [Some(Gpr::T9.preg()), None, None],
            fixed_stack_slots: Vec::new(),
        }
    })
}

/// Returns the [`PRegSet`] of all O32 ABI-volatile allocatable registers clobbered by a call,
/// excluding any fixed return registers (`excluded_rets`) so `regalloc2` sees no def/clobber conflict.
pub(crate) fn call_clobbers(excluded_rets: &[PReg]) -> PRegSet {
    let mut set = PRegSet::empty();
    for r in 2..=15u8 {
        let preg = Gpr(r).preg();
        if !excluded_rets.contains(&preg) {
            set.add(preg);
        }
    }
    set
}
