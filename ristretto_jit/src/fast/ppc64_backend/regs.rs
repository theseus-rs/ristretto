//! `PowerPC64` big-endian register definitions and [`regalloc2::MachineEnv`] configuration.
//!
//! Register assignments match both 64-bit `PowerPC` `ELFv1` (`powerpc64-unknown-linux-gnu`) and
//! `ELFv2` (`powerpc64-unknown-linux-musl`) Linux ABIs:
//!
//! - **GPRs (`r0..r31`)**:
//!   - `r0`: reserved volatile scratch (cannot serve as D-form base register)
//!   - `r1`: stack pointer (16-byte aligned, back-chain at `0(r1)`)
//!   - `r2`: TOC pointer (preserved in prologue/epilogue; loaded from OPD on `ELFv1` calls)
//!   - `r3..r10`: preferred volatile argument / return registers (`r3` = arg0 & return)
//!   - `r11`: reserved volatile scratch (address materialization / large offsets / move temp)
//!   - `r12`: `regalloc2` integer scratch + indirect call target/OPD register (`ELFv2` requires `r12`)
//!   - `r13`: reserved Linux TLS thread pointer (never modified)
//!   - `r14..r31`: non-preferred callee-saved GPRs (saved only when allocated)
//! - **FPRs (`f0..f31`)**:
//!   - `f0`: `regalloc2` float scratch + conversion helper scratch
//!   - `f1..f13`: preferred volatile FP argument / return registers (`f1` = FP arg0 & return)
//!   - `f14..f31`: non-preferred callee-saved FPRs
//! - **VMX/`AltiVec` VRs (`v0..v31`)**:
//!   - `v0`: `regalloc2` vector scratch
//!   - `v1`: reserved vector scratch (unaligned `lvsl`/`vperm` & splat temp)
//!   - `v2..v19`: preferred volatile VMX registers (`v2..v13` = ABI vector args)
//!   - `v20..v31`: non-preferred callee-saved VMX registers

use regalloc2::{MachineEnv, PReg, PRegSet, RegClass};
use std::sync::OnceLock;

/// PowerPC general-purpose register (`0..=31`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Gpr(pub(crate) u8);

impl Gpr {
    pub(crate) const R0: Self = Self(0);
    pub(crate) const SP: Self = Self(1);
    pub(crate) const TOC: Self = Self(2);
    pub(crate) const R3: Self = Self(3);
    pub(crate) const R4: Self = Self(4);
    pub(crate) const R5: Self = Self(5);
    pub(crate) const R6: Self = Self(6);
    pub(crate) const R7: Self = Self(7);
    pub(crate) const R8: Self = Self(8);
    pub(crate) const R9: Self = Self(9);
    pub(crate) const R10: Self = Self(10);
    pub(crate) const R11: Self = Self(11);
    pub(crate) const R12: Self = Self(12);

    /// Hardware register number (`0..=31`).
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

    /// Returns `true` if this register is callee-saved (`r14..=r31`).
    #[inline]
    pub(crate) const fn is_callee_saved(self) -> bool {
        self.0 >= 14 && self.0 <= 31
    }
}

/// PowerPC floating-point register (`0..=31`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Fpr(pub(crate) u8);

impl Fpr {
    pub(crate) const F0: Self = Self(0);
    pub(crate) const F1: Self = Self(1);

    /// Hardware register number (`0..=31`).
    #[inline]
    pub(crate) const fn hw(self) -> u8 {
        self.0
    }

    /// Converts to a [`regalloc2::PReg`].
    #[inline]
    pub(crate) const fn preg(self) -> PReg {
        PReg::new(self.0 as usize, RegClass::Float)
    }

    /// Converts from a [`regalloc2::PReg`] of class [`RegClass::Float`].
    #[inline]
    pub(crate) fn from_preg(preg: PReg) -> Self {
        debug_assert_eq!(preg.class(), RegClass::Float);
        Self(u8::try_from(preg.hw_enc()).unwrap_or(0))
    }

    /// Returns `true` if this register is callee-saved (`f14..=f31`).
    #[inline]
    pub(crate) const fn is_callee_saved(self) -> bool {
        self.0 >= 14 && self.0 <= 31
    }
}

/// PowerPC VMX/AltiVec 128-bit vector register (`0..=31`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Vr(pub(crate) u8);

impl Vr {
    pub(crate) const V0: Self = Self(0);
    pub(crate) const V1: Self = Self(1);

    /// Hardware register number (`0..=31`).
    #[inline]
    pub(crate) const fn hw(self) -> u8 {
        self.0
    }

    /// Converts to a [`regalloc2::PReg`].
    #[inline]
    pub(crate) const fn preg(self) -> PReg {
        PReg::new(self.0 as usize, RegClass::Vector)
    }

    /// Converts from a [`regalloc2::PReg`] of class [`RegClass::Vector`].
    #[inline]
    pub(crate) fn from_preg(preg: PReg) -> Self {
        debug_assert_eq!(preg.class(), RegClass::Vector);
        Self(u8::try_from(preg.hw_enc()).unwrap_or(0))
    }

    /// Returns `true` if this register is callee-saved (`v20..=v31`).
    #[inline]
    pub(crate) const fn is_callee_saved(self) -> bool {
        self.0 >= 20 && self.0 <= 31
    }
}

/// PowerPC integer argument registers (`r3..=r10`).
pub(crate) const INT_ARG_REGS: [Gpr; 8] = [
    Gpr::R3,
    Gpr::R4,
    Gpr::R5,
    Gpr::R6,
    Gpr::R7,
    Gpr::R8,
    Gpr::R9,
    Gpr::R10,
];

/// PowerPC floating-point argument registers (`f1..=f13`).
pub(crate) const FLOAT_ARG_REGS: [Fpr; 13] = [
    Fpr(1),
    Fpr(2),
    Fpr(3),
    Fpr(4),
    Fpr(5),
    Fpr(6),
    Fpr(7),
    Fpr(8),
    Fpr(9),
    Fpr(10),
    Fpr(11),
    Fpr(12),
    Fpr(13),
];

/// PowerPC VMX/AltiVec vector argument registers (`v2..=v13`).
pub(crate) const VEC_ARG_REGS: [Vr; 12] = [
    Vr(2),
    Vr(3),
    Vr(4),
    Vr(5),
    Vr(6),
    Vr(7),
    Vr(8),
    Vr(9),
    Vr(10),
    Vr(11),
    Vr(12),
    Vr(13),
];

/// Returns the cached [`regalloc2::MachineEnv`] for `PowerPC64` big-endian (ISA 2.02 + VMX).
pub(crate) fn machine_env() -> &'static MachineEnv {
    static ENV: OnceLock<MachineEnv> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut pref_int = PRegSet::empty();
        for r in 3..=10u8 {
            pref_int.add(Gpr(r).preg());
        }
        let mut nonpref_int = PRegSet::empty();
        for r in 14..=31u8 {
            nonpref_int.add(Gpr(r).preg());
        }

        let mut pref_float = PRegSet::empty();
        for f in 1..=13u8 {
            pref_float.add(Fpr(f).preg());
        }
        let mut nonpref_float = PRegSet::empty();
        for f in 14..=31u8 {
            nonpref_float.add(Fpr(f).preg());
        }

        let mut pref_vec = PRegSet::empty();
        for v in 2..=19u8 {
            pref_vec.add(Vr(v).preg());
        }
        let mut nonpref_vec = PRegSet::empty();
        for v in 20..=31u8 {
            nonpref_vec.add(Vr(v).preg());
        }

        MachineEnv {
            preferred_regs_by_class: [pref_int, pref_float, pref_vec],
            non_preferred_regs_by_class: [nonpref_int, nonpref_float, nonpref_vec],
            scratch_by_class: [
                Some(Gpr::R12.preg()),
                Some(Fpr::F0.preg()),
                Some(Vr::V0.preg()),
            ],
            fixed_stack_slots: Vec::new(),
        }
    })
}

/// Returns the [`PRegSet`] of all ABI-volatile allocatable registers clobbered by a call,
/// excluding any fixed return register (`excluded_ret`) so `regalloc2` does not see a
/// clobber-vs-def conflict on the return register.
pub(crate) fn call_clobbers(excluded_ret: Option<PReg>) -> PRegSet {
    let mut set = PRegSet::empty();
    for r in 3..=10u8 {
        let preg = Gpr(r).preg();
        if excluded_ret != Some(preg) {
            set.add(preg);
        }
    }
    for f in 1..=13u8 {
        let preg = Fpr(f).preg();
        if excluded_ret != Some(preg) {
            set.add(preg);
        }
    }
    for v in 2..=19u8 {
        let preg = Vr(v).preg();
        if excluded_ret != Some(preg) {
            set.add(preg);
        }
    }
    set
}
