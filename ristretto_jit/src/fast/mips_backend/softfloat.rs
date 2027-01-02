//! Pure soft-float (`f32`/`f64`), 64-bit integer div/rem/bitop, and 64-bit `portable_atomic`
//! runtime helpers invoked by MIPS32 O32 JIT-compiled code.
//!
//! All helpers pass/return floats as raw `u32`/`u64` IEEE-754 bit patterns in integer GPRs so
//! JIT-compiled MIPS32/R5900 code emits **zero** COP1/FPU instructions and maintains 100% exact
//! Java IEEE-754 semantics (including NaN canonicalization and saturating float-to-int conversions).
//!
//! All 64-bit atomic helpers delegate directly to [`portable_atomic::AtomicU64`], guaranteeing
//! full memory-ordering and striped-lock coherence with Rust GC/monitor/IC accesses on 32-bit
//! MIPS targets lacking `target_has_atomic = "64"`.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::float_cmp,
    reason = "low-level JVM IEEE-754 and bit-pattern runtime helpers intentionally perform exact casts and exact IEEE comparisons"
)]

use portable_atomic::AtomicU64;
use std::sync::atomic::Ordering;

/// Well-known MIPS32 runtime helper IDs resolved by `SharedJitArena`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MipsBuiltin {
    // 64-bit integer division / remainder
    Sdiv64 = 0,
    Udiv64 = 1,
    Srem64 = 2,
    Urem64 = 3,
    // Bit operations (avoiding MIPS32-only clz / rotr / popcnt)
    Clz32 = 4,
    Ctz32 = 5,
    Popcnt32 = 6,
    Clz64 = 7,
    Ctz64 = 8,
    Popcnt64 = 9,
    // Soft-float f32 binary / unary / compare
    F32Add = 10,
    F32Sub = 11,
    F32Mul = 12,
    F32Div = 13,
    F32Sqrt = 14,
    F32Min = 15,
    F32Max = 16,
    F32Ceil = 17,
    F32Floor = 18,
    F32Trunc = 19,
    F32Nearest = 20,
    F32Cmp = 21,
    // Soft-float f64 binary / unary / compare
    F64Add = 22,
    F64Sub = 23,
    F64Mul = 24,
    F64Div = 25,
    F64Sqrt = 26,
    F64Min = 27,
    F64Max = 28,
    F64Ceil = 29,
    F64Floor = 30,
    F64Trunc = 31,
    F64Nearest = 32,
    F64Cmp = 33,
    // Soft-float conversions
    F32ToF64 = 34,
    F64ToF32 = 35,
    I32ToF32 = 36,
    U32ToF32 = 37,
    I64ToF32 = 38,
    U64ToF32 = 39,
    I32ToF64 = 40,
    U32ToF64 = 41,
    I64ToF64 = 42,
    U64ToF64 = 43,
    F32ToI32Sat = 44,
    F32ToU32Sat = 45,
    F32ToI64Sat = 46,
    F32ToU64Sat = 47,
    F64ToI32Sat = 48,
    F64ToU32Sat = 49,
    F64ToI64Sat = 50,
    F64ToU64Sat = 51,
    // Coherent 64-bit portable_atomic::AtomicU64 helpers
    AtomicLoad64 = 52,
    AtomicStore64 = 53,
    AtomicCas64 = 54,
    AtomicRmw64 = 55,
    // Exact fma (rare, e.g. Math.fma)
    F32Fma = 56,
    F64Fma = 57,
    // 64-bit high multiply (used by Cranelift constant division lowering)
    Smulhi64 = 58,
    Umulhi64 = 59,
}

impl MipsBuiltin {
    /// Returns the runtime `extern "C"` function pointer address for this builtin.
    #[must_use]
    pub fn addr(self) -> usize {
        match self {
            Self::Sdiv64 => mips_sdiv64 as *const () as usize,
            Self::Udiv64 => mips_udiv64 as *const () as usize,
            Self::Srem64 => mips_srem64 as *const () as usize,
            Self::Urem64 => mips_urem64 as *const () as usize,
            Self::Clz32 => mips_clz32 as *const () as usize,
            Self::Ctz32 => mips_ctz32 as *const () as usize,
            Self::Popcnt32 => mips_popcnt32 as *const () as usize,
            Self::Clz64 => mips_clz64 as *const () as usize,
            Self::Ctz64 => mips_ctz64 as *const () as usize,
            Self::Popcnt64 => mips_popcnt64 as *const () as usize,
            Self::F32Add => mips_f32_add as *const () as usize,
            Self::F32Sub => mips_f32_sub as *const () as usize,
            Self::F32Mul => mips_f32_mul as *const () as usize,
            Self::F32Div => mips_f32_div as *const () as usize,
            Self::F32Sqrt => mips_f32_sqrt as *const () as usize,
            Self::F32Min => mips_f32_min as *const () as usize,
            Self::F32Max => mips_f32_max as *const () as usize,
            Self::F32Ceil => mips_f32_ceil as *const () as usize,
            Self::F32Floor => mips_f32_floor as *const () as usize,
            Self::F32Trunc => mips_f32_trunc as *const () as usize,
            Self::F32Nearest => mips_f32_nearest as *const () as usize,
            Self::F32Cmp => mips_f32_cmp as *const () as usize,
            Self::F64Add => mips_f64_add as *const () as usize,
            Self::F64Sub => mips_f64_sub as *const () as usize,
            Self::F64Mul => mips_f64_mul as *const () as usize,
            Self::F64Div => mips_f64_div as *const () as usize,
            Self::F64Sqrt => mips_f64_sqrt as *const () as usize,
            Self::F64Min => mips_f64_min as *const () as usize,
            Self::F64Max => mips_f64_max as *const () as usize,
            Self::F64Ceil => mips_f64_ceil as *const () as usize,
            Self::F64Floor => mips_f64_floor as *const () as usize,
            Self::F64Trunc => mips_f64_trunc as *const () as usize,
            Self::F64Nearest => mips_f64_nearest as *const () as usize,
            Self::F64Cmp => mips_f64_cmp as *const () as usize,
            Self::F32ToF64 => mips_f32_to_f64 as *const () as usize,
            Self::F64ToF32 => mips_f64_to_f32 as *const () as usize,
            Self::I32ToF32 => mips_i32_to_f32 as *const () as usize,
            Self::U32ToF32 => mips_u32_to_f32 as *const () as usize,
            Self::I64ToF32 => mips_i64_to_f32 as *const () as usize,
            Self::U64ToF32 => mips_u64_to_f32 as *const () as usize,
            Self::I32ToF64 => mips_i32_to_f64 as *const () as usize,
            Self::U32ToF64 => mips_u32_to_f64 as *const () as usize,
            Self::I64ToF64 => mips_i64_to_f64 as *const () as usize,
            Self::U64ToF64 => mips_u64_to_f64 as *const () as usize,
            Self::F32ToI32Sat => mips_f32_to_i32_sat as *const () as usize,
            Self::F32ToU32Sat => mips_f32_to_u32_sat as *const () as usize,
            Self::F32ToI64Sat => mips_f32_to_i64_sat as *const () as usize,
            Self::F32ToU64Sat => mips_f32_to_u64_sat as *const () as usize,
            Self::F64ToI32Sat => mips_f64_to_i32_sat as *const () as usize,
            Self::F64ToU32Sat => mips_f64_to_u32_sat as *const () as usize,
            Self::F64ToI64Sat => mips_f64_to_i64_sat as *const () as usize,
            Self::F64ToU64Sat => mips_f64_to_u64_sat as *const () as usize,
            Self::AtomicLoad64 => mips_atomic_load64 as *const () as usize,
            Self::AtomicStore64 => mips_atomic_store64 as *const () as usize,
            Self::AtomicCas64 => mips_atomic_cas64 as *const () as usize,
            Self::AtomicRmw64 => mips_atomic_rmw64 as *const () as usize,
            Self::F32Fma => mips_f32_fma as *const () as usize,
            Self::F64Fma => mips_f64_fma as *const () as usize,
            Self::Smulhi64 => mips_smulhi64 as *const () as usize,
            Self::Umulhi64 => mips_umulhi64 as *const () as usize,
        }
    }
}

/// Float comparison encoding matching `mips_f32_cmp` / `mips_f64_cmp` condition code argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum SoftFloatCc {
    Equal = 0,
    NotEqual = 1,
    LessThan = 2,
    LessThanOrEqual = 3,
    GreaterThan = 4,
    GreaterThanOrEqual = 5,
    Ordered = 6,
    Unordered = 7,
    UnorderedOrEqual = 8,
    UnorderedOrLessThan = 9,
    UnorderedOrLessThanOrEqual = 10,
    UnorderedOrGreaterThan = 11,
    UnorderedOrGreaterThanOrEqual = 12,
    OrderedNotEqual = 13,
}

/// Atomic RMW op encoding for `mips_atomic_rmw64`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MipsAtomicRmwCode {
    Xchg = 0,
    Add = 1,
    Sub = 2,
    And = 3,
    Or = 4,
    Xor = 5,
}

// ---- 64-bit integer div/rem & bit operations ----

extern "C" fn mips_sdiv64(a: i64, b: i64) -> i64 {
    if b == 0 {
        0
    } else if a == i64::MIN && b == -1 {
        i64::MIN
    } else {
        a.wrapping_div(b)
    }
}

extern "C" fn mips_udiv64(a: u64, b: u64) -> u64 {
    a.checked_div(b).unwrap_or(0)
}

extern "C" fn mips_srem64(a: i64, b: i64) -> i64 {
    if b == 0 || (a == i64::MIN && b == -1) {
        0
    } else {
        a.wrapping_rem(b)
    }
}

extern "C" fn mips_urem64(a: u64, b: u64) -> u64 {
    if b == 0 { 0 } else { a % b }
}

extern "C" fn mips_smulhi64(a: i64, b: i64) -> i64 {
    ((i128::from(a).wrapping_mul(i128::from(b))) >> 64) as i64
}

extern "C" fn mips_umulhi64(a: u64, b: u64) -> u64 {
    ((u128::from(a).wrapping_mul(u128::from(b))) >> 64) as u64
}

extern "C" fn mips_clz32(x: u32) -> u32 {
    x.leading_zeros()
}

extern "C" fn mips_ctz32(x: u32) -> u32 {
    x.trailing_zeros()
}

extern "C" fn mips_popcnt32(x: u32) -> u32 {
    x.count_ones()
}

extern "C" fn mips_clz64(x: u64) -> u64 {
    u64::from(x.leading_zeros())
}

extern "C" fn mips_ctz64(x: u64) -> u64 {
    u64::from(x.trailing_zeros())
}

extern "C" fn mips_popcnt64(x: u64) -> u64 {
    u64::from(x.count_ones())
}

// ---- Pure soft-float f32 helpers (passed as raw u32 bits in GPRs) ----

extern "C" fn mips_f32_add(a: u32, b: u32) -> u32 {
    (f32::from_bits(a) + f32::from_bits(b)).to_bits()
}
extern "C" fn mips_f32_sub(a: u32, b: u32) -> u32 {
    (f32::from_bits(a) - f32::from_bits(b)).to_bits()
}
extern "C" fn mips_f32_mul(a: u32, b: u32) -> u32 {
    (f32::from_bits(a) * f32::from_bits(b)).to_bits()
}
extern "C" fn mips_f32_div(a: u32, b: u32) -> u32 {
    (f32::from_bits(a) / f32::from_bits(b)).to_bits()
}
extern "C" fn mips_f32_sqrt(a: u32) -> u32 {
    f32::from_bits(a).sqrt().to_bits()
}
extern "C" fn mips_f32_min(a: u32, b: u32) -> u32 {
    let fa = f32::from_bits(a);
    let fb = f32::from_bits(b);
    if fa.is_nan() || fb.is_nan() {
        f32::NAN.to_bits()
    } else if fa == 0.0 && fb == 0.0 {
        a | b // -0.0 wins over +0.0
    } else if fa < fb {
        a
    } else {
        b
    }
}
extern "C" fn mips_f32_max(a: u32, b: u32) -> u32 {
    let fa = f32::from_bits(a);
    let fb = f32::from_bits(b);
    if fa.is_nan() || fb.is_nan() {
        f32::NAN.to_bits()
    } else if fa == 0.0 && fb == 0.0 {
        a & b // +0.0 wins over -0.0
    } else if fa > fb {
        a
    } else {
        b
    }
}
extern "C" fn mips_f32_ceil(a: u32) -> u32 {
    f32::from_bits(a).ceil().to_bits()
}
extern "C" fn mips_f32_floor(a: u32) -> u32 {
    f32::from_bits(a).floor().to_bits()
}
extern "C" fn mips_f32_trunc(a: u32) -> u32 {
    f32::from_bits(a).trunc().to_bits()
}
extern "C" fn mips_f32_nearest(a: u32) -> u32 {
    f32::from_bits(a).round_ties_even().to_bits()
}
extern "C" fn mips_f32_fma(a: u32, b: u32, c: u32) -> u32 {
    libm::fmaf(f32::from_bits(a), f32::from_bits(b), f32::from_bits(c)).to_bits()
}

extern "C" fn mips_f32_cmp(cc: u32, a: u32, b: u32) -> u32 {
    let fa = f32::from_bits(a);
    let fb = f32::from_bits(b);
    let unord = fa.is_nan() || fb.is_nan();
    let res = match cc {
        0 => !unord && fa == fb,
        1 => unord || fa != fb,
        2 => !unord && fa < fb,
        3 => !unord && fa <= fb,
        4 => !unord && fa > fb,
        5 => !unord && fa >= fb,
        6 => !unord,
        7 => unord,
        8 => unord || fa == fb,
        9 => unord || fa < fb,
        10 => unord || fa <= fb,
        11 => unord || fa > fb,
        12 => unord || fa >= fb,
        13 => !unord && fa != fb,
        _ => false,
    };
    u32::from(res)
}

// ---- Pure soft-float f64 helpers (passed as raw u64 bits in GPR pairs) ----

extern "C" fn mips_f64_add(a: u64, b: u64) -> u64 {
    (f64::from_bits(a) + f64::from_bits(b)).to_bits()
}
extern "C" fn mips_f64_sub(a: u64, b: u64) -> u64 {
    (f64::from_bits(a) - f64::from_bits(b)).to_bits()
}
extern "C" fn mips_f64_mul(a: u64, b: u64) -> u64 {
    (f64::from_bits(a) * f64::from_bits(b)).to_bits()
}
extern "C" fn mips_f64_div(a: u64, b: u64) -> u64 {
    (f64::from_bits(a) / f64::from_bits(b)).to_bits()
}
extern "C" fn mips_f64_sqrt(a: u64) -> u64 {
    f64::from_bits(a).sqrt().to_bits()
}
extern "C" fn mips_f64_min(a: u64, b: u64) -> u64 {
    let fa = f64::from_bits(a);
    let fb = f64::from_bits(b);
    if fa.is_nan() || fb.is_nan() {
        f64::NAN.to_bits()
    } else if fa == 0.0 && fb == 0.0 {
        a | b
    } else if fa < fb {
        a
    } else {
        b
    }
}
extern "C" fn mips_f64_max(a: u64, b: u64) -> u64 {
    let fa = f64::from_bits(a);
    let fb = f64::from_bits(b);
    if fa.is_nan() || fb.is_nan() {
        f64::NAN.to_bits()
    } else if fa == 0.0 && fb == 0.0 {
        a & b
    } else if fa > fb {
        a
    } else {
        b
    }
}
extern "C" fn mips_f64_ceil(a: u64) -> u64 {
    f64::from_bits(a).ceil().to_bits()
}
extern "C" fn mips_f64_floor(a: u64) -> u64 {
    f64::from_bits(a).floor().to_bits()
}
extern "C" fn mips_f64_trunc(a: u64) -> u64 {
    f64::from_bits(a).trunc().to_bits()
}
extern "C" fn mips_f64_nearest(a: u64) -> u64 {
    f64::from_bits(a).round_ties_even().to_bits()
}
extern "C" fn mips_f64_fma(a: u64, b: u64, c: u64) -> u64 {
    libm::fma(f64::from_bits(a), f64::from_bits(b), f64::from_bits(c)).to_bits()
}

extern "C" fn mips_f64_cmp(cc: u32, a: u64, b: u64) -> u32 {
    let fa = f64::from_bits(a);
    let fb = f64::from_bits(b);
    let unord = fa.is_nan() || fb.is_nan();
    let res = match cc {
        0 => !unord && fa == fb,
        1 => unord || fa != fb,
        2 => !unord && fa < fb,
        3 => !unord && fa <= fb,
        4 => !unord && fa > fb,
        5 => !unord && fa >= fb,
        6 => !unord,
        7 => unord,
        8 => unord || fa == fb,
        9 => unord || fa < fb,
        10 => unord || fa <= fb,
        11 => unord || fa > fb,
        12 => unord || fa >= fb,
        13 => !unord && fa != fb,
        _ => false,
    };
    u32::from(res)
}

// ---- Conversions ----

extern "C" fn mips_f32_to_f64(a: u32) -> u64 {
    f64::from(f32::from_bits(a)).to_bits()
}
extern "C" fn mips_f64_to_f32(a: u64) -> u32 {
    (f64::from_bits(a) as f32).to_bits()
}
extern "C" fn mips_i32_to_f32(a: i32) -> u32 {
    (a as f32).to_bits()
}
extern "C" fn mips_u32_to_f32(a: u32) -> u32 {
    (a as f32).to_bits()
}
extern "C" fn mips_i64_to_f32(a: i64) -> u32 {
    (a as f32).to_bits()
}
extern "C" fn mips_u64_to_f32(a: u64) -> u32 {
    (a as f32).to_bits()
}
extern "C" fn mips_i32_to_f64(a: i32) -> u64 {
    f64::from(a).to_bits()
}
extern "C" fn mips_u32_to_f64(a: u32) -> u64 {
    f64::from(a).to_bits()
}
extern "C" fn mips_i64_to_f64(a: i64) -> u64 {
    (a as f64).to_bits()
}
extern "C" fn mips_u64_to_f64(a: u64) -> u64 {
    (a as f64).to_bits()
}
extern "C" fn mips_f32_to_i32_sat(a: u32) -> i32 {
    let f = f32::from_bits(a);
    if f.is_nan() { 0 } else { f as i32 }
}
extern "C" fn mips_f32_to_u32_sat(a: u32) -> u32 {
    let f = f32::from_bits(a);
    if f.is_nan() { 0 } else { f as u32 }
}
extern "C" fn mips_f32_to_i64_sat(a: u32) -> i64 {
    let f = f32::from_bits(a);
    if f.is_nan() { 0 } else { f as i64 }
}
extern "C" fn mips_f32_to_u64_sat(a: u32) -> u64 {
    let f = f32::from_bits(a);
    if f.is_nan() { 0 } else { f as u64 }
}
extern "C" fn mips_f64_to_i32_sat(a: u64) -> i32 {
    let f = f64::from_bits(a);
    if f.is_nan() { 0 } else { f as i32 }
}
extern "C" fn mips_f64_to_u32_sat(a: u64) -> u32 {
    let f = f64::from_bits(a);
    if f.is_nan() { 0 } else { f as u32 }
}
extern "C" fn mips_f64_to_i64_sat(a: u64) -> i64 {
    let f = f64::from_bits(a);
    if f.is_nan() { 0 } else { f as i64 }
}
extern "C" fn mips_f64_to_u64_sat(a: u64) -> u64 {
    let f = f64::from_bits(a);
    if f.is_nan() { 0 } else { f as u64 }
}

// ---- Coherent 64-bit portable_atomic::AtomicU64 helpers ----

/// # Safety
/// `addr` must point to a valid 8-byte aligned [`portable_atomic::AtomicU64`].
unsafe extern "C" fn mips_atomic_load64(addr: *const AtomicU64) -> u64 {
    // SAFETY: caller guarantees `addr` points to a valid aligned `AtomicU64`.
    unsafe { (&*addr).load(Ordering::SeqCst) }
}

/// # Safety
/// `addr` must point to a valid 8-byte aligned [`portable_atomic::AtomicU64`].
unsafe extern "C" fn mips_atomic_store64(addr: *const AtomicU64, val: u64) {
    // SAFETY: caller guarantees `addr` points to a valid aligned `AtomicU64`.
    unsafe {
        (&*addr).store(val, Ordering::SeqCst);
    }
}

/// # Safety
/// `addr` must point to a valid 8-byte aligned [`portable_atomic::AtomicU64`].
unsafe extern "C" fn mips_atomic_cas64(addr: *const AtomicU64, expected: u64, desired: u64) -> u64 {
    // SAFETY: caller guarantees `addr` points to a valid aligned `AtomicU64`.
    match unsafe {
        (&*addr).compare_exchange(expected, desired, Ordering::SeqCst, Ordering::SeqCst)
    } {
        Ok(prev) | Err(prev) => prev,
    }
}

/// # Safety
/// `addr` must point to a valid 8-byte aligned [`portable_atomic::AtomicU64`].
unsafe extern "C" fn mips_atomic_rmw64(addr: *const AtomicU64, op: u32, val: u64) -> u64 {
    // SAFETY: caller guarantees `addr` points to a valid aligned `AtomicU64`.
    let atom = unsafe { &*addr };
    match op {
        0 => atom.swap(val, Ordering::SeqCst),
        1 => atom.fetch_add(val, Ordering::SeqCst),
        2 => atom.fetch_sub(val, Ordering::SeqCst),
        3 => atom.fetch_and(val, Ordering::SeqCst),
        4 => atom.fetch_or(val, Ordering::SeqCst),
        5 => atom.fetch_xor(val, Ordering::SeqCst),
        _ => atom.load(Ordering::SeqCst),
    }
}

// ---- Integer-bit O32 wrappers for runtime float helpers (hard-float & soft-float MIPS32 safe) ----

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
pub(crate) extern "C" fn mips_frem(a: u32, b: u32) -> u32 {
    crate::fast::compiler::jit_frem(f32::from_bits(a), f32::from_bits(b)).to_bits()
}

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
pub(crate) extern "C" fn mips_drem(a: u64, b: u64) -> u64 {
    crate::fast::compiler::jit_drem(f64::from_bits(a), f64::from_bits(b)).to_bits()
}

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
pub(crate) extern "C" fn mips_sin(a: u64) -> u64 {
    crate::fast::compiler::jit_sin(f64::from_bits(a)).to_bits()
}

#[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
pub(crate) extern "C" fn mips_cos(a: u64) -> u64 {
    crate::fast::compiler::jit_cos(f64::from_bits(a)).to_bits()
}
