//! SIMD-assisted scanning kernels for Green Tea marking, sweeping, and card-table scans.
//!
//! Uses pure stable `std::arch` intrinsics with runtime feature detection on `x86_64`
//! (`AVX-512F+BW+VL` -> `AVX2` -> `SSE2`), compile-time `aarch64` NEON and `wasm32` `simd128`
//! where enabled, and a portable scalar fallback for Miri and other architectures.

use crate::header::ObjectHeader;
use portable_atomic::AtomicU64;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

/// Detected SIMD tier on `x86_64` (cached once in an atomic byte).
#[cfg(all(target_arch = "x86_64", not(miri)))]
const TIER_UNINIT: u8 = 0;
#[cfg(all(target_arch = "x86_64", not(miri)))]
const TIER_SSE2: u8 = 1;
#[cfg(all(target_arch = "x86_64", not(miri)))]
const TIER_AVX2: u8 = 2;
#[cfg(all(target_arch = "x86_64", not(miri)))]
const TIER_AVX512: u8 = 3;

#[cfg(all(target_arch = "x86_64", not(miri)))]
static X86_SIMD_TIER: AtomicU8 = AtomicU8::new(TIER_UNINIT);

/// Cached runtime AltiVec/VMX capability on `powerpc64` Linux (`0` = uninit, `1` = scalar, `2` = VMX).
#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
static PPC64_VMX_STATE: AtomicU8 = AtomicU8::new(0);

/// Cached runtime R5900 128-bit MMI SIMD capability on `mips` Linux (`0` = uninit, `1` = scalar, `2` = MMI).
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
static MIPS_R5900_MMI_STATE: AtomicU8 = AtomicU8::new(0);

#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[inline]
fn mips_has_r5900_mmi() -> bool {
    let cached = MIPS_R5900_MMI_STATE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    // Standard 32-bit O32 `frno7/linux` (`CONFIG_32BIT=y`, `CONFIG_CPU_R5900=y`) kernels only
    // save/restore the lower 32 bits of user GPRs `$8..$15` (`sw`/`lw`) on hardware interrupts;
    // any IRQ arriving mid-MMI sequence would clobber bits `[127:32]` of live 128-bit registers
    // and silently corrupt GC bitmaps. Default to `false` on O32 Linux and require BOTH explicit
    // opt-in (`RISTRETTO_MIPS_MMI=1`) on kernels patched for full 128-bit GPR context saving AND
    // `/proc/cpuinfo` confirming an R5900 CPU (preventing SIGILL on non-R5900 MIPS32 CPUs).
    let opted_in = matches!(
        std::env::var("RISTRETTO_MIPS_MMI").ok().as_deref(),
        Some("1" | "true" | "on")
    );
    let has = opted_in
        && std::fs::read_to_string("/proc/cpuinfo")
            .is_ok_and(|s| s.contains("R5900") || s.contains("r5900"));
    MIPS_R5900_MMI_STATE.store(if has { 2 } else { 1 }, Ordering::Relaxed);
    has
}

/// 16-byte aligned 128-bit buffer for PS2 R5900 MMI `lq`/`sq` quadword operations.
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct MmiAligned16([u8; 16]);

/// 16-byte aligned 32-byte buffer for 2 × 128-bit PS2 R5900 MMI operations (8 × 32-bit pointers).
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    target_pointer_width = "32",
    not(miri)
))]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct MmiAligned32([usize; 8]);

#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    target_pointer_width = "32",
    not(miri)
))]
const _: () = assert!(size_of::<MmiAligned32>() == 32);

/// 16-byte aligned 64-byte buffer for 4 × 128-bit PS2 R5900 MMI operations.
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct MmiAligned64([u64; 8]);

#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
#[inline]
fn ppc64_has_vmx() -> bool {
    const AT_HWCAP: libc::c_ulong = 16;
    const PPC_FEATURE_HAS_ALTIVEC: libc::c_ulong = 0x1000_0000;
    let cached = PPC64_VMX_STATE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    // SAFETY: `getauxval(AT_HWCAP)` is a read-only process-wide kernel auxv lookup on Linux.
    let hwcap = unsafe { libc::getauxval(AT_HWCAP) };
    let has = (hwcap & PPC_FEATURE_HAS_ALTIVEC) != 0;
    PPC64_VMX_STATE.store(if has { 2 } else { 1 }, Ordering::Relaxed);
    has
}

/// 16-byte aligned 128-bit vector buffer for Power ISA 2.02 VMX `lvx`/`stvx` instructions.
#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct VmxAligned16([u8; 16]);

/// 16-byte aligned 64-byte buffer for 4 × 128-bit VMX operations.
#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct VmxAligned64([u64; 8]);

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[inline]
fn x86_simd_tier() -> u8 {
    let cached = X86_SIMD_TIER.load(Ordering::Relaxed);
    if cached != TIER_UNINIT {
        return cached;
    }
    let detected = if std::arch::is_x86_feature_detected!("avx512f")
        && std::arch::is_x86_feature_detected!("avx512bw")
        && std::arch::is_x86_feature_detected!("avx512vl")
    {
        TIER_AVX512
    } else if std::arch::is_x86_feature_detected!("avx2") {
        TIER_AVX2
    } else {
        TIER_SSE2
    };
    X86_SIMD_TIER.store(detected, Ordering::Relaxed);
    detected
}

// ===========================================================================
// Kernel 1: Green Tea 8 KiB Page `seen & !scanned` Diff (8 × u64 = 64 bytes)
// ===========================================================================

/// Computes `out[i] = seen[i] & !scanned[i]` across an 8-word (64-byte cache-line)
/// Green Tea marking page bitmap, returning `true` iff at least one unscanned bit exists.
#[inline]
#[must_use]
pub(crate) fn page_bitmap_diff(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        match x86_simd_tier() {
            TIER_AVX512 => {
                // SAFETY: `x86_simd_tier()` verified AVX-512F support on this CPU.
                unsafe { page_bitmap_diff_avx512(seen, scanned, out) }
            }
            TIER_AVX2 => {
                // SAFETY: `x86_simd_tier()` verified AVX2 support on this CPU.
                unsafe { page_bitmap_diff_avx2(seen, scanned, out) }
            }
            _ => {
                // SAFETY: SSE2 is baseline on all `x86_64` CPUs.
                unsafe { page_bitmap_diff_sse2(seen, scanned, out) }
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(miri)))]
    {
        // SAFETY: NEON is enabled on this `aarch64` target.
        unsafe { page_bitmap_diff_neon(seen, scanned, out) }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128", not(miri)))]
    {
        // SAFETY: `simd128` is enabled on this `wasm32` target.
        unsafe { page_bitmap_diff_wasm(seen, scanned, out) }
    }
    #[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
    {
        if ppc64_has_vmx() {
            // SAFETY: `ppc64_has_vmx()` verified `PPC_FEATURE_HAS_ALTIVEC` via `AT_HWCAP`.
            unsafe { page_bitmap_diff_vmx(seen, scanned, out) }
        } else {
            page_bitmap_diff_scalar(seen, scanned, out)
        }
    }
    #[cfg(all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        not(miri)
    ))]
    {
        if mips_has_r5900_mmi() {
            // SAFETY: `mips_has_r5900_mmi()` verified PS2 R5900 CPU support.
            unsafe { page_bitmap_diff_r5900_mmi(seen, scanned, out) }
        } else {
            page_bitmap_diff_scalar(seen, scanned, out)
        }
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", not(miri)),
        all(target_arch = "aarch64", target_feature = "neon", not(miri)),
        all(target_arch = "wasm32", target_feature = "simd128", not(miri)),
        all(target_arch = "powerpc64", target_os = "linux", not(miri)),
        all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux",
            not(miri)
        )
    )))]
    page_bitmap_diff_scalar(seen, scanned, out)
}

#[inline]
#[must_use]
pub(crate) fn page_bitmap_diff_scalar(
    seen: &[u64; 8],
    scanned: &[u64; 8],
    out: &mut [u64; 8],
) -> bool {
    let mut acc = 0u64;
    for i in 0..8 {
        if let (Some(&s), Some(&sc), Some(dst)) = (seen.get(i), scanned.get(i), out.get_mut(i)) {
            let d = s & !sc;
            *dst = d;
            acc |= d;
        }
    }
    acc != 0
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx512f")]
unsafe fn page_bitmap_diff_avx512(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    use std::arch::x86_64::{
        _mm512_andnot_si512, _mm512_loadu_si512, _mm512_storeu_si512, _mm512_test_epi64_mask,
    };
    // SAFETY: arrays are 64 bytes (`[u64; 8]`).
    unsafe {
        let v_seen = _mm512_loadu_si512(seen.as_ptr().cast());
        let v_scanned = _mm512_loadu_si512(scanned.as_ptr().cast());
        let diff = _mm512_andnot_si512(v_scanned, v_seen);
        _mm512_storeu_si512(out.as_mut_ptr().cast(), diff);
        _mm512_test_epi64_mask(diff, diff) != 0
    }
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx2")]
unsafe fn page_bitmap_diff_avx2(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    use std::arch::x86_64::{
        _mm256_andnot_si256, _mm256_loadu_si256, _mm256_or_si256, _mm256_storeu_si256,
        _mm256_testz_si256,
    };
    // SAFETY: arrays are 64 bytes (`2 × 32 B`).
    unsafe {
        let s0 = _mm256_loadu_si256(seen.as_ptr().cast());
        let c0 = _mm256_loadu_si256(scanned.as_ptr().cast());
        let d0 = _mm256_andnot_si256(c0, s0);
        _mm256_storeu_si256(out.as_mut_ptr().cast(), d0);

        let s1 = _mm256_loadu_si256(seen.as_ptr().add(4).cast());
        let c1 = _mm256_loadu_si256(scanned.as_ptr().add(4).cast());
        let d1 = _mm256_andnot_si256(c1, s1);
        _mm256_storeu_si256(out.as_mut_ptr().add(4).cast(), d1);

        let any = _mm256_or_si256(d0, d1);
        _mm256_testz_si256(any, any) == 0
    }
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "sse2")]
unsafe fn page_bitmap_diff_sse2(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    use std::arch::x86_64::{
        _mm_andnot_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_setzero_si128, _mm_storeu_si128,
    };
    // SAFETY: arrays are 64 bytes (`4 × 16 B`).
    unsafe {
        let mut acc = _mm_setzero_si128();
        for chunk in 0..4 {
            let off = chunk * 2;
            let s = _mm_loadu_si128(seen.as_ptr().add(off).cast());
            let c = _mm_loadu_si128(scanned.as_ptr().add(off).cast());
            let d = _mm_andnot_si128(c, s);
            _mm_storeu_si128(out.as_mut_ptr().add(off).cast(), d);
            acc = _mm_or_si128(acc, d);
        }
        let zero = _mm_setzero_si128();
        _mm_movemask_epi8(_mm_cmpeq_epi8(acc, zero)) != 0xFFFF
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn page_bitmap_diff_neon(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    use std::arch::aarch64::{
        vbicq_u64, vdupq_n_u64, vgetq_lane_u64, vld1q_u64, vorrq_u64, vst1q_u64,
    };
    // SAFETY: arrays are 64 bytes (`4 × 16 B`).
    unsafe {
        let mut acc = vdupq_n_u64(0);
        for chunk in 0..4 {
            let off = chunk * 2;
            let s = vld1q_u64(seen.as_ptr().add(off));
            let c = vld1q_u64(scanned.as_ptr().add(off));
            let d = vbicq_u64(s, c);
            vst1q_u64(out.as_mut_ptr().add(off), d);
            acc = vorrq_u64(acc, d);
        }
        (vgetq_lane_u64::<0>(acc) | vgetq_lane_u64::<1>(acc)) != 0
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128", not(miri)))]
#[target_feature(enable = "simd128")]
unsafe fn page_bitmap_diff_wasm(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    use std::arch::wasm32::{
        i64x2_splat, v128_andnot, v128_any_true, v128_load, v128_or, v128_store,
    };
    // SAFETY: arrays are 64 bytes (`4 × 16 B`).
    unsafe {
        let mut acc = i64x2_splat(0);
        for chunk in 0..4 {
            let off = chunk * 2;
            let s = v128_load(seen.as_ptr().add(off).cast());
            let c = v128_load(scanned.as_ptr().add(off).cast());
            let d = v128_andnot(s, c);
            v128_store(out.as_mut_ptr().add(off).cast(), d);
            acc = v128_or(acc, d);
        }
        v128_any_true(acc)
    }
}

// ===========================================================================
// Kernel 2: 64-Word Sweep Bitmap Cleanup (`starts & (marks | preserve)`)
// ===========================================================================

/// Computes `out_live[i] = starts[i] & (marks[i] | preserve[i])` across all 64 words (512 B)
/// of a block's granule bitmaps, writing changed words back to `starts`.
pub(crate) fn sweep_granule_bitmaps(
    starts: &[AtomicU64; 64],
    marks: &[AtomicU64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    let mut s_buf = [0u64; 64];
    let mut m_buf = [0u64; 64];
    for i in 0..64 {
        if let (Some(s_slot), Some(m_slot), Some(s_dst), Some(m_dst)) = (
            starts.get(i),
            marks.get(i),
            s_buf.get_mut(i),
            m_buf.get_mut(i),
        ) {
            *s_dst = s_slot.load(Ordering::Acquire);
            *m_dst = m_slot.load(Ordering::Acquire);
        }
    }
    sweep_bitmaps_compute(&s_buf, &m_buf, preserve, out_live);
    for i in 0..64 {
        if let (Some(&prev), Some(&live), Some(s_slot)) =
            (s_buf.get(i), out_live.get(i), starts.get(i))
            && live != prev
        {
            s_slot.store(live, Ordering::Release);
        }
    }
}

#[inline]
pub(crate) fn sweep_bitmaps_compute(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        match x86_simd_tier() {
            TIER_AVX512 => {
                // SAFETY: `x86_simd_tier()` verified AVX-512F support.
                unsafe {
                    sweep_bitmaps_avx512(starts, marks, preserve, out_live);
                }
            }
            TIER_AVX2 => {
                // SAFETY: `x86_simd_tier()` verified AVX2 support.
                unsafe {
                    sweep_bitmaps_avx2(starts, marks, preserve, out_live);
                }
            }
            _ => {
                sweep_bitmaps_scalar(starts, marks, preserve, out_live);
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(miri)))]
    {
        // SAFETY: NEON is enabled on `aarch64`.
        unsafe {
            sweep_bitmaps_neon(starts, marks, preserve, out_live);
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128", not(miri)))]
    {
        // SAFETY: `simd128` is enabled on `wasm32`.
        unsafe {
            sweep_bitmaps_wasm(starts, marks, preserve, out_live);
        }
    }
    #[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
    {
        if ppc64_has_vmx() {
            // SAFETY: `ppc64_has_vmx()` verified `PPC_FEATURE_HAS_ALTIVEC`.
            unsafe {
                sweep_bitmaps_vmx(starts, marks, preserve, out_live);
            }
        } else {
            sweep_bitmaps_scalar(starts, marks, preserve, out_live);
        }
    }
    #[cfg(all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        not(miri)
    ))]
    {
        if mips_has_r5900_mmi() {
            // SAFETY: `mips_has_r5900_mmi()` verified PS2 R5900 CPU support.
            unsafe {
                sweep_bitmaps_r5900_mmi(starts, marks, preserve, out_live);
            }
        } else {
            sweep_bitmaps_scalar(starts, marks, preserve, out_live);
        }
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", not(miri)),
        all(target_arch = "aarch64", target_feature = "neon", not(miri)),
        all(target_arch = "wasm32", target_feature = "simd128", not(miri)),
        all(target_arch = "powerpc64", target_os = "linux", not(miri)),
        all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux",
            not(miri)
        )
    )))]
    sweep_bitmaps_scalar(starts, marks, preserve, out_live);
}

pub(crate) fn sweep_bitmaps_scalar(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    for i in 0..64 {
        let s = starts.get(i).copied().unwrap_or(0);
        let m = marks.get(i).copied().unwrap_or(0);
        let p = preserve.and_then(|arr| arr.get(i).copied()).unwrap_or(0);
        if let Some(dst) = out_live.get_mut(i) {
            *dst = s & (m | p);
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx512f")]
unsafe fn sweep_bitmaps_avx512(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    use std::arch::x86_64::{
        _mm512_and_si512, _mm512_loadu_si512, _mm512_or_si512, _mm512_storeu_si512,
    };
    // SAFETY: 64 × u64 = 8 × 64-byte AVX-512 vectors.
    unsafe {
        for chunk in 0..8 {
            let off = chunk * 8;
            let s = _mm512_loadu_si512(starts.as_ptr().add(off).cast());
            let mut m = _mm512_loadu_si512(marks.as_ptr().add(off).cast());
            if let Some(p_arr) = preserve {
                let p = _mm512_loadu_si512(p_arr.as_ptr().add(off).cast());
                m = _mm512_or_si512(m, p);
            }
            _mm512_storeu_si512(
                out_live.as_mut_ptr().add(off).cast(),
                _mm512_and_si512(s, m),
            );
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx2")]
unsafe fn sweep_bitmaps_avx2(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    use std::arch::x86_64::{
        _mm256_and_si256, _mm256_loadu_si256, _mm256_or_si256, _mm256_storeu_si256,
    };
    // SAFETY: 64 × u64 = 16 × 32-byte AVX2 vectors.
    unsafe {
        for chunk in 0..16 {
            let off = chunk * 4;
            let s = _mm256_loadu_si256(starts.as_ptr().add(off).cast());
            let mut m = _mm256_loadu_si256(marks.as_ptr().add(off).cast());
            if let Some(p_arr) = preserve {
                let p = _mm256_loadu_si256(p_arr.as_ptr().add(off).cast());
                m = _mm256_or_si256(m, p);
            }
            _mm256_storeu_si256(
                out_live.as_mut_ptr().add(off).cast(),
                _mm256_and_si256(s, m),
            );
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn sweep_bitmaps_neon(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    use std::arch::aarch64::{vandq_u64, vld1q_u64, vorrq_u64, vst1q_u64};
    // SAFETY: 64 × u64 = 32 × 16-byte NEON vectors.
    unsafe {
        for chunk in 0..32 {
            let off = chunk * 2;
            let s = vld1q_u64(starts.as_ptr().add(off));
            let mut m = vld1q_u64(marks.as_ptr().add(off));
            if let Some(p_arr) = preserve {
                let p = vld1q_u64(p_arr.as_ptr().add(off));
                m = vorrq_u64(m, p);
            }
            vst1q_u64(out_live.as_mut_ptr().add(off), vandq_u64(s, m));
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128", not(miri)))]
#[target_feature(enable = "simd128")]
unsafe fn sweep_bitmaps_wasm(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    use std::arch::wasm32::{v128_and, v128_load, v128_or, v128_store};
    // SAFETY: 64 × u64 = 32 × 16-byte wasm simd128 vectors.
    unsafe {
        for chunk in 0..32 {
            let off = chunk * 2;
            let s = v128_load(starts.as_ptr().add(off).cast());
            let mut m = v128_load(marks.as_ptr().add(off).cast());
            if let Some(p_arr) = preserve {
                let p = v128_load(p_arr.as_ptr().add(off).cast());
                m = v128_or(m, p);
            }
            v128_store(out_live.as_mut_ptr().add(off).cast(), v128_and(s, m));
        }
    }
}

// ===========================================================================
// Kernel 3: Bulk Dirty-Card Scanner (64 / 32 / 16 cards per iteration)
// ===========================================================================

/// Scans `len` card bytes starting at `cards`, invoking `on_dirty(rel_idx)` for every card
/// whose byte value differs from `clean_byte`.
///
/// # Safety
/// `cards` must be valid for reads of `len` contiguous `AtomicU8` card slots.
pub(crate) unsafe fn visit_dirty_cards(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    mut on_dirty: impl FnMut(usize),
) {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        match x86_simd_tier() {
            TIER_AVX512 => {
                // SAFETY: caller guarantees `cards..cards+len` readable; AVX-512BW verified.
                unsafe {
                    visit_dirty_cards_avx512(cards, len, clean_byte, &mut on_dirty);
                }
            }
            TIER_AVX2 => {
                // SAFETY: caller guarantees `cards..cards+len` readable; AVX2 verified.
                unsafe {
                    visit_dirty_cards_avx2(cards, len, clean_byte, &mut on_dirty);
                }
            }
            _ => {
                // SAFETY: caller guarantees `cards..cards+len` readable; SSE2 is baseline.
                unsafe {
                    visit_dirty_cards_sse2(cards, len, clean_byte, &mut on_dirty);
                }
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", not(miri)))]
    {
        // SAFETY: caller guarantees `cards..cards+len` readable; NEON enabled.
        unsafe {
            visit_dirty_cards_neon(cards, len, clean_byte, &mut on_dirty);
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128", not(miri)))]
    {
        // SAFETY: caller guarantees `cards..cards+len` readable; simd128 enabled.
        unsafe {
            visit_dirty_cards_wasm(cards, len, clean_byte, &mut on_dirty);
        }
    }
    #[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
    {
        if ppc64_has_vmx() {
            // SAFETY: caller guarantees `cards..cards+len` readable; VMX verified via `AT_HWCAP`.
            unsafe {
                visit_dirty_cards_vmx(cards, len, clean_byte, &mut on_dirty);
            }
        } else {
            // SAFETY: caller guarantees `cards..cards+len` readable.
            unsafe {
                visit_dirty_cards_scalar(cards, len, clean_byte, &mut on_dirty);
            }
        }
    }
    #[cfg(all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        not(miri)
    ))]
    {
        if mips_has_r5900_mmi() {
            // SAFETY: caller guarantees `cards..cards+len` readable; R5900 MMI verified at runtime.
            unsafe {
                visit_dirty_cards_r5900_mmi(cards, len, clean_byte, &mut on_dirty);
            }
        } else {
            // SAFETY: caller guarantees `cards..cards+len` readable.
            unsafe {
                visit_dirty_cards_scalar(cards, len, clean_byte, &mut on_dirty);
            }
        }
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", not(miri)),
        all(target_arch = "aarch64", target_feature = "neon", not(miri)),
        all(target_arch = "wasm32", target_feature = "simd128", not(miri)),
        all(target_arch = "powerpc64", target_os = "linux", not(miri)),
        all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux",
            not(miri)
        )
    )))]
    // SAFETY: caller guarantees `cards..cards+len` readable.
    unsafe {
        visit_dirty_cards_scalar(cards, len, clean_byte, &mut on_dirty);
    }
}

pub(crate) unsafe fn visit_dirty_cards_scalar(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    let clean_word = u64::from_ne_bytes([clean_byte; 8]);
    let mut i = 0usize;
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len`.
        let word = unsafe {
            u64::from_ne_bytes([
                (&*cards.add(i)).load(Ordering::Relaxed),
                (&*cards.add(i + 1)).load(Ordering::Relaxed),
                (&*cards.add(i + 2)).load(Ordering::Relaxed),
                (&*cards.add(i + 3)).load(Ordering::Relaxed),
                (&*cards.add(i + 4)).load(Ordering::Relaxed),
                (&*cards.add(i + 5)).load(Ordering::Relaxed),
                (&*cards.add(i + 6)).load(Ordering::Relaxed),
                (&*cards.add(i + 7)).load(Ordering::Relaxed),
            ])
        };
        if word != clean_word {
            std::sync::atomic::fence(Ordering::Acquire);
            for off in 0..8 {
                // SAFETY: `i + off < len`.
                if unsafe { (&*cards.add(i + off)).load(Ordering::Acquire) } != clean_byte {
                    on_dirty(i + off);
                }
            }
        }
        i += 8;
    }
    while i < len {
        // SAFETY: `i < len`.
        if unsafe { (&*cards.add(i)).load(Ordering::Acquire) } != clean_byte {
            on_dirty(i);
        }
        i += 1;
    }
}

/// Atomically snapshots `N` contiguous `AtomicU8` card slots into a local stack buffer using
/// `Ordering::Relaxed` so SIMD comparisons never issue non-atomic loads against shared memory
/// mutated concurrently by write barriers.
#[cfg(any(
    all(target_arch = "x86_64", not(miri)),
    all(target_arch = "aarch64", target_feature = "neon", not(miri)),
    all(target_arch = "wasm32", target_feature = "simd128", not(miri)),
    all(target_arch = "powerpc64", target_os = "linux", not(miri)),
    all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        not(miri)
    ),
))]
#[inline]
unsafe fn snapshot_atomic_cards<const N: usize>(cards: *const AtomicU8) -> [u8; N] {
    // SAFETY: Caller guarantees `cards..cards + N` are valid readable `AtomicU8` elements.
    std::array::from_fn(|k| unsafe { (&*cards.add(k)).load(Ordering::Relaxed) })
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx512f", enable = "avx512bw")]
unsafe fn visit_dirty_cards_avx512(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    use std::arch::x86_64::{_mm512_cmpneq_epi8_mask, _mm512_loadu_si512, _mm512_set1_epi8};
    // SAFETY: `i + 64 <= len` bounds every 64-byte atomic snapshot and local SIMD load.
    unsafe {
        let clean = _mm512_set1_epi8(clean_byte.cast_signed());
        let mut i = 0usize;
        while i + 64 <= len {
            let buf = snapshot_atomic_cards::<64>(cards.add(i));
            let v = _mm512_loadu_si512(buf.as_ptr().cast());
            let mut dirty_mask = _mm512_cmpneq_epi8_mask(v, clean);
            if dirty_mask != 0 {
                std::sync::atomic::fence(Ordering::Acquire);
                while dirty_mask != 0 {
                    let bit = dirty_mask.trailing_zeros() as usize;
                    dirty_mask &= dirty_mask - 1;
                    if (&*cards.add(i + bit)).load(Ordering::Acquire) != clean_byte {
                        on_dirty(i + bit);
                    }
                }
            }
            i += 64;
        }
        if i < len {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "avx2")]
unsafe fn visit_dirty_cards_avx2(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    use std::arch::x86_64::{
        _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_movemask_epi8, _mm256_set1_epi8,
    };
    // SAFETY: `i + 32 <= len` bounds every 32-byte atomic snapshot and local SIMD load.
    unsafe {
        let clean = _mm256_set1_epi8(clean_byte.cast_signed());
        let mut i = 0usize;
        while i + 32 <= len {
            let buf = snapshot_atomic_cards::<32>(cards.add(i));
            let v = _mm256_loadu_si256(buf.as_ptr().cast());
            let eq_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, clean)).cast_unsigned();
            let mut dirty_mask = !eq_mask;
            if dirty_mask != 0 {
                std::sync::atomic::fence(Ordering::Acquire);
                while dirty_mask != 0 {
                    let bit = dirty_mask.trailing_zeros() as usize;
                    dirty_mask &= dirty_mask - 1;
                    if (&*cards.add(i + bit)).load(Ordering::Acquire) != clean_byte {
                        on_dirty(i + bit);
                    }
                }
            }
            i += 32;
        }
        if i < len {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

#[cfg(all(target_arch = "x86_64", not(miri)))]
#[target_feature(enable = "sse2")]
unsafe fn visit_dirty_cards_sse2(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    use std::arch::x86_64::{_mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8};
    // SAFETY: `i + 16 <= len` bounds every 16-byte atomic snapshot and local SIMD load.
    unsafe {
        let clean = _mm_set1_epi8(clean_byte.cast_signed());
        let mut i = 0usize;
        while i + 16 <= len {
            let buf = snapshot_atomic_cards::<16>(cards.add(i));
            let v = _mm_loadu_si128(buf.as_ptr().cast());
            let eq_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, clean)).cast_unsigned();
            let mut dirty_mask = (!eq_mask) & 0xFFFF;
            if dirty_mask != 0 {
                std::sync::atomic::fence(Ordering::Acquire);
                while dirty_mask != 0 {
                    let bit = dirty_mask.trailing_zeros() as usize;
                    dirty_mask &= dirty_mask - 1;
                    if (&*cards.add(i + bit)).load(Ordering::Acquire) != clean_byte {
                        on_dirty(i + bit);
                    }
                }
            }
            i += 16;
        }
        if i < len {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon", not(miri)))]
#[target_feature(enable = "neon")]
unsafe fn visit_dirty_cards_neon(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    use std::arch::aarch64::{vceqq_u8, vdupq_n_u8, vld1q_u8, vminvq_u8};
    // SAFETY: `i + 16 <= len` bounds every 16-byte atomic snapshot and local SIMD load.
    unsafe {
        let clean = vdupq_n_u8(clean_byte);
        let mut i = 0usize;
        while i + 16 <= len {
            let buf = snapshot_atomic_cards::<16>(cards.add(i));
            let v = vld1q_u8(buf.as_ptr());
            let eq = vceqq_u8(v, clean);
            if vminvq_u8(eq) == 0 {
                for off in 0..16 {
                    if (&*cards.add(i + off)).load(Ordering::Acquire) != clean_byte {
                        on_dirty(i + off);
                    }
                }
            }
            i += 16;
        }
        if i < len {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128", not(miri)))]
#[target_feature(enable = "simd128")]
unsafe fn visit_dirty_cards_wasm(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    use std::arch::wasm32::{u8x16_bitmask, u8x16_eq, u8x16_splat, v128_load};
    // SAFETY: `i + 16 <= len` bounds every 16-byte atomic snapshot and local SIMD load.
    unsafe {
        let clean = u8x16_splat(clean_byte);
        let mut i = 0usize;
        while i + 16 <= len {
            let buf = snapshot_atomic_cards::<16>(cards.add(i));
            let v = v128_load(buf.as_ptr().cast());
            let eq_mask = u32::from(u8x16_bitmask(u8x16_eq(v, clean)));
            let mut dirty_mask = (!eq_mask) & 0xFFFF;
            if dirty_mask != 0 {
                std::sync::atomic::fence(Ordering::Acquire);
                while dirty_mask != 0 {
                    let bit = dirty_mask.trailing_zeros() as usize;
                    dirty_mask &= dirty_mask - 1;
                    if (&*cards.add(i + bit)).load(Ordering::Acquire) != clean_byte {
                        on_dirty(i + bit);
                    }
                }
            }
            i += 16;
        }
        if i < len {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

// ===========================================================================
// Kernel 4: Non-Null Reference Array & Inline Instance Pointer-Bitmap Scanner
// ===========================================================================

/// Scans `len` contiguous `AtomicPtr<ObjectHeader>` reference slots using SIMD non-null
/// filtering, invoking `on_non_null(child)` for every non-null reference (with `Acquire` fence).
///
/// # Safety
/// `slots` must point to `len` valid, aligned `AtomicPtr<ObjectHeader>` elements.
pub(crate) unsafe fn scan_ref_slots(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    mut on_non_null: impl FnMut(*mut ObjectHeader),
) {
    #[cfg(all(target_arch = "x86_64", target_pointer_width = "64", not(miri)))]
    {
        match x86_simd_tier() {
            TIER_AVX512 => {
                // SAFETY: caller guarantees `slots..slots+len` readable; AVX-512F verified.
                unsafe {
                    scan_ref_slots_avx512(slots, len, &mut on_non_null);
                }
            }
            TIER_AVX2 => {
                // SAFETY: caller guarantees `slots..slots+len` readable; AVX2 verified.
                unsafe {
                    scan_ref_slots_avx2(slots, len, &mut on_non_null);
                }
            }
            _ => {
                // SAFETY: caller guarantees `slots..slots+len` readable; SSE2 is baseline.
                unsafe {
                    scan_ref_slots_sse2(slots, len, &mut on_non_null);
                }
            }
        }
    }
    #[cfg(all(
        target_arch = "aarch64",
        target_pointer_width = "64",
        target_feature = "neon",
        not(miri)
    ))]
    {
        // SAFETY: caller guarantees `slots..slots+len` readable; NEON enabled.
        unsafe {
            scan_ref_slots_neon(slots, len, &mut on_non_null);
        }
    }
    #[cfg(all(
        target_arch = "powerpc64",
        target_os = "linux",
        target_pointer_width = "64",
        not(miri)
    ))]
    {
        if ppc64_has_vmx() {
            // SAFETY: caller guarantees `slots..slots+len` readable; VMX verified via `AT_HWCAP`.
            unsafe {
                scan_ref_slots_vmx(slots, len, &mut on_non_null);
            }
        } else {
            // SAFETY: caller guarantees `slots..slots+len` readable.
            unsafe {
                scan_ref_slots_scalar(slots, len, &mut on_non_null);
            }
        }
    }
    #[cfg(all(
        target_arch = "mips",
        target_endian = "little",
        target_os = "linux",
        target_pointer_width = "32",
        not(miri)
    ))]
    {
        if mips_has_r5900_mmi() {
            // SAFETY: caller guarantees `slots..slots+len` readable; R5900 MMI verified at runtime.
            unsafe {
                scan_ref_slots_r5900_mmi(slots, len, &mut on_non_null);
            }
        } else {
            // SAFETY: caller guarantees `slots..slots+len` readable.
            unsafe {
                scan_ref_slots_scalar(slots, len, &mut on_non_null);
            }
        }
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", target_pointer_width = "64", not(miri)),
        all(
            target_arch = "aarch64",
            target_pointer_width = "64",
            target_feature = "neon",
            not(miri)
        ),
        all(
            target_arch = "powerpc64",
            target_os = "linux",
            target_pointer_width = "64",
            not(miri)
        ),
        all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux",
            target_pointer_width = "32",
            not(miri)
        )
    )))]
    // SAFETY: caller guarantees `slots..slots+len` readable.
    unsafe {
        scan_ref_slots_scalar(slots, len, &mut on_non_null);
    }
}

pub(crate) unsafe fn scan_ref_slots_scalar(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    let mut i = 0usize;
    while i + 4 <= len {
        // SAFETY: `i + 4 <= len`.
        let (c0, c1, c2, c3) = unsafe {
            (
                (&*slots.add(i)).load(Ordering::Relaxed),
                (&*slots.add(i + 1)).load(Ordering::Relaxed),
                (&*slots.add(i + 2)).load(Ordering::Relaxed),
                (&*slots.add(i + 3)).load(Ordering::Relaxed),
            )
        };
        if ((c0 as usize) | (c1 as usize) | (c2 as usize) | (c3 as usize)) != 0 {
            for lane in 0..4 {
                // Reload with `Ordering::Acquire` so ThreadSanitizer models the happens-before
                // edge with mutator `Release` publication stores (matching the SIMD paths below).
                // SAFETY: `i + lane < len`.
                let child = unsafe { (&*slots.add(i + lane)).load(Ordering::Acquire) };
                if !child.is_null() {
                    on_non_null(child);
                }
            }
        }
        i += 4;
    }
    while i < len {
        // SAFETY: `i < len`.
        let child = unsafe { (&*slots.add(i)).load(Ordering::Acquire) };
        if !child.is_null() {
            on_non_null(child);
        }
        i += 1;
    }
}

/// Atomically snapshots `N` contiguous `AtomicPtr<ObjectHeader>` slots into a local stack buffer
/// using `Ordering::Relaxed` so SIMD non-null filtering never issues non-atomic loads against
/// heap slots mutated concurrently by mutator threads.
#[cfg(any(
    all(target_arch = "x86_64", target_pointer_width = "64", not(miri)),
    all(
        target_arch = "aarch64",
        target_pointer_width = "64",
        target_feature = "neon",
        not(miri)
    ),
    all(
        target_arch = "powerpc64",
        target_os = "linux",
        target_pointer_width = "64",
        not(miri)
    ),
))]
#[inline]
unsafe fn snapshot_atomic_ptrs<const N: usize>(slots: *const AtomicPtr<ObjectHeader>) -> [u64; N] {
    // SAFETY: Caller guarantees `slots..slots + N` are valid readable `AtomicPtr<ObjectHeader>` slots.
    std::array::from_fn(|k| unsafe { (&*slots.add(k)).load(Ordering::Relaxed).addr() as u64 })
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64", not(miri)))]
#[target_feature(enable = "avx512f")]
unsafe fn scan_ref_slots_avx512(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    use std::arch::x86_64::{_mm512_loadu_si512, _mm512_test_epi64_mask};
    // SAFETY: `i + 8 <= len` bounds every 64-byte atomic snapshot and local SIMD load.
    unsafe {
        let mut i = 0usize;
        while i + 8 <= len {
            let buf = snapshot_atomic_ptrs::<8>(slots.add(i));
            let v = _mm512_loadu_si512(buf.as_ptr().cast());
            let mut non_null = _mm512_test_epi64_mask(v, v);
            if non_null != 0 {
                while non_null != 0 {
                    let lane = non_null.trailing_zeros() as usize;
                    non_null &= non_null - 1;
                    let child = (&*slots.add(i + lane)).load(Ordering::Acquire);
                    if !child.is_null() {
                        on_non_null(child);
                    }
                }
            }
            i += 8;
        }
        if i < len {
            scan_ref_slots_scalar(slots.add(i), len - i, on_non_null);
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64", not(miri)))]
#[target_feature(enable = "avx2")]
unsafe fn scan_ref_slots_avx2(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    use std::arch::x86_64::{
        _mm256_castsi256_pd, _mm256_cmpeq_epi64, _mm256_loadu_si256, _mm256_movemask_pd,
        _mm256_setzero_si256,
    };
    // SAFETY: `i + 4 <= len` bounds every 32-byte atomic snapshot and local SIMD load.
    unsafe {
        let zero = _mm256_setzero_si256();
        let mut i = 0usize;
        while i + 4 <= len {
            let buf = snapshot_atomic_ptrs::<4>(slots.add(i));
            let v = _mm256_loadu_si256(buf.as_ptr().cast());
            let eq_mask = _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpeq_epi64(v, zero)));
            let mut non_null = (!eq_mask.cast_unsigned()) & 0xF;
            if non_null != 0 {
                while non_null != 0 {
                    let lane = non_null.trailing_zeros() as usize;
                    non_null &= non_null - 1;
                    let child = (&*slots.add(i + lane)).load(Ordering::Acquire);
                    if !child.is_null() {
                        on_non_null(child);
                    }
                }
            }
            i += 4;
        }
        if i < len {
            scan_ref_slots_scalar(slots.add(i), len - i, on_non_null);
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64", not(miri)))]
#[target_feature(enable = "sse2")]
unsafe fn scan_ref_slots_sse2(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    use std::arch::x86_64::{
        _mm_cmpeq_epi32, _mm_loadu_si128, _mm_movemask_epi8, _mm_setzero_si128,
    };
    // SAFETY: `i + 2 <= len` bounds every 16-byte atomic snapshot and local SIMD load.
    unsafe {
        let zero = _mm_setzero_si128();
        let mut i = 0usize;
        while i + 2 <= len {
            let buf = snapshot_atomic_ptrs::<2>(slots.add(i));
            let v = _mm_loadu_si128(buf.as_ptr().cast());
            let eq32 = _mm_movemask_epi8(_mm_cmpeq_epi32(v, zero)).cast_unsigned();
            if eq32 != 0xFFFF {
                if (eq32 & 0x00FF) != 0x00FF {
                    let c0 = (&*slots.add(i)).load(Ordering::Acquire);
                    if !c0.is_null() {
                        on_non_null(c0);
                    }
                }
                if (eq32 & 0xFF00) != 0xFF00 {
                    let c1 = (&*slots.add(i + 1)).load(Ordering::Acquire);
                    if !c1.is_null() {
                        on_non_null(c1);
                    }
                }
            }
            i += 2;
        }
        if i < len {
            let c = (&*slots.add(i)).load(Ordering::Acquire);
            if !c.is_null() {
                on_non_null(c);
            }
        }
    }
}

#[cfg(all(
    target_arch = "aarch64",
    target_pointer_width = "64",
    target_feature = "neon",
    not(miri)
))]
#[target_feature(enable = "neon")]
unsafe fn scan_ref_slots_neon(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    use std::arch::aarch64::{vgetq_lane_u64, vld1q_u64};
    // SAFETY: `i + 2 <= len` bounds every 16-byte atomic snapshot and local SIMD load.
    unsafe {
        let mut i = 0usize;
        while i + 2 <= len {
            let buf = snapshot_atomic_ptrs::<2>(slots.add(i));
            let v = vld1q_u64(buf.as_ptr());
            let a = vgetq_lane_u64::<0>(v);
            let b = vgetq_lane_u64::<1>(v);
            if (a | b) != 0 {
                if a != 0 {
                    let c0 = (&*slots.add(i)).load(Ordering::Acquire);
                    if !c0.is_null() {
                        on_non_null(c0);
                    }
                }
                if b != 0 {
                    let c1 = (&*slots.add(i + 1)).load(Ordering::Acquire);
                    if !c1.is_null() {
                        on_non_null(c1);
                    }
                }
            }
            i += 2;
        }
        if i < len {
            let c = (&*slots.add(i)).load(Ordering::Acquire);
            if !c.is_null() {
                on_non_null(c);
            }
        }
    }
}

/// `PowerPC64` Power ISA 2.02 VMX/AltiVec Green Tea bitmap diff (`out = seen & !scanned`).
/// Uses 16-byte aligned stack staging so `lvx`/`stvx` never depend on caller alignment.
#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
unsafe fn page_bitmap_diff_vmx(seen: &[u64; 8], scanned: &[u64; 8], out: &mut [u64; 8]) -> bool {
    let s = VmxAligned64(*seen);
    let c = VmxAligned64(*scanned);
    let mut o = VmxAligned64([0u64; 8]);
    let mut any_nonzero: u64;
    // SAFETY: `s`, `c`, `o` are 16-byte aligned 64-byte structs (`4 × 16 B`); VMX verified via
    // `AT_HWCAP`. Uses only volatile vector registers `v0..v5` and `cr6`.
    // `off` uses `reg_nonzero` because Power ISA `lvx`/`stvx` treat `rA == 0` as literal `0`.
    unsafe {
        std::arch::asm!(
            ".machine push",
            ".machine altivec",
            "vxor 5, 5, 5",
            "lvx 0, 0, {s_ptr}",
            "lvx 1, 0, {c_ptr}",
            "vandc 2, 0, 1",
            "stvx 2, 0, {o_ptr}",
            "vor 5, 5, 2",
            "li {off}, 16",
            "lvx 0, {off}, {s_ptr}",
            "lvx 1, {off}, {c_ptr}",
            "vandc 2, 0, 1",
            "stvx 2, {off}, {o_ptr}",
            "vor 5, 5, 2",
            "li {off}, 32",
            "lvx 0, {off}, {s_ptr}",
            "lvx 1, {off}, {c_ptr}",
            "vandc 2, 0, 1",
            "stvx 2, {off}, {o_ptr}",
            "vor 5, 5, 2",
            "li {off}, 48",
            "lvx 0, {off}, {s_ptr}",
            "lvx 1, {off}, {c_ptr}",
            "vandc 2, 0, 1",
            "stvx 2, {off}, {o_ptr}",
            "vor 5, 5, 2",
            "vxor 4, 4, 4",
            "vcmpequw. 3, 5, 4",
            "mfcr {res}",
            ".machine pop",
            s_ptr = in(reg) s.0.as_ptr(),
            c_ptr = in(reg) c.0.as_ptr(),
            o_ptr = in(reg) o.0.as_mut_ptr(),
            off = out(reg_nonzero) _,
            res = out(reg) any_nonzero,
            out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _,
            out("cr6") _,
            options(nostack),
        );
    }
    *out = o.0;
    // CR6 bit 0 (IBM bit 24, LSB bit 7 of CR) is set by `vcmpequw.` iff all 4 words equal zero.
    (any_nonzero & (1 << 7)) == 0
}

/// `PowerPC64` Power ISA 2.02 VMX/AltiVec sweep bitmap cleanup (`out = starts & (marks | preserve)`).
#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
unsafe fn sweep_bitmaps_vmx(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    #[repr(C, align(16))]
    struct VmxAligned512([u64; 64]);

    let s = VmxAligned512(*starts);
    let m = VmxAligned512(*marks);
    let p = preserve.map(|arr| VmxAligned512(*arr));
    let mut o = VmxAligned512([0u64; 64]);
    let p_ptr = p.as_ref().map_or(std::ptr::null(), |v| v.0.as_ptr());

    for byte_off in (0..512usize).step_by(16) {
        if p_ptr.is_null() {
            // SAFETY: `s`, `m`, `o` are 16-byte aligned 512-byte buffers; `byte_off < 512`.
            // `off` uses `reg_nonzero` because Power ISA `lvx`/`stvx` treat `rA == 0` as literal `0`.
            unsafe {
                std::arch::asm!(
                    ".machine push",
                    ".machine altivec",
                    "lvx 0, {off}, {s_ptr}",
                    "lvx 1, {off}, {m_ptr}",
                    "vand 2, 0, 1",
                    "stvx 2, {off}, {o_ptr}",
                    ".machine pop",
                    off = in(reg_nonzero) byte_off,
                    s_ptr = in(reg) s.0.as_ptr(),
                    m_ptr = in(reg) m.0.as_ptr(),
                    o_ptr = in(reg) o.0.as_mut_ptr(),
                    out("v0") _, out("v1") _, out("v2") _,
                    options(nostack, preserves_flags),
                );
            }
        } else {
            // SAFETY: `s`, `m`, `p`, `o` are 16-byte aligned 512-byte buffers; `byte_off < 512`.
            // `off` uses `reg_nonzero` because Power ISA `lvx`/`stvx` treat `rA == 0` as literal `0`.
            unsafe {
                std::arch::asm!(
                    ".machine push",
                    ".machine altivec",
                    "lvx 0, {off}, {s_ptr}",
                    "lvx 1, {off}, {m_ptr}",
                    "lvx 3, {off}, {p_ptr}",
                    "vor 1, 1, 3",
                    "vand 2, 0, 1",
                    "stvx 2, {off}, {o_ptr}",
                    ".machine pop",
                    off = in(reg_nonzero) byte_off,
                    s_ptr = in(reg) s.0.as_ptr(),
                    m_ptr = in(reg) m.0.as_ptr(),
                    p_ptr = in(reg) p_ptr,
                    o_ptr = in(reg) o.0.as_mut_ptr(),
                    out("v0") _, out("v1") _, out("v2") _, out("v3") _,
                    options(nostack, preserves_flags),
                );
            }
        }
    }
    *out_live = o.0;
}

/// `PowerPC64` Power ISA 2.02 VMX/AltiVec bulk dirty-card scanner (16 cards per vector compare).
#[cfg(all(target_arch = "powerpc64", target_os = "linux", not(miri)))]
unsafe fn visit_dirty_cards_vmx(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    let clean_vec = VmxAligned16([clean_byte; 16]);
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len`.
        let buf = VmxAligned16(unsafe { snapshot_atomic_cards::<16>(cards.add(i)) });
        let mut cr_val: u64;
        // SAFETY: `buf` and `clean_vec` are 16-byte aligned; `vcmpequb.` sets CR6 bit 0 iff all
        // 16 bytes match `clean_byte`.
        unsafe {
            std::arch::asm!(
                ".machine push",
                ".machine altivec",
                "lvx 0, 0, {buf_ptr}",
                "lvx 1, 0, {clean_ptr}",
                "vcmpequb. 2, 0, 1",
                "mfcr {cr}",
                ".machine pop",
                buf_ptr = in(reg) buf.0.as_ptr(),
                clean_ptr = in(reg) clean_vec.0.as_ptr(),
                cr = out(reg) cr_val,
                out("v0") _, out("v1") _, out("v2") _,
                out("cr6") _,
                options(nostack, readonly),
            );
        }
        if (cr_val & (1 << 7)) == 0 {
            std::sync::atomic::fence(Ordering::Acquire);
            for off in 0..16 {
                // SAFETY: `i + off < len`.
                if unsafe { (&*cards.add(i + off)).load(Ordering::Acquire) } != clean_byte {
                    on_dirty(i + off);
                }
            }
        }
        i += 16;
    }
    if i < len {
        // SAFETY: `i < len`.
        unsafe {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

/// `PowerPC64` Power ISA 2.02 VMX/AltiVec non-null reference slot scanner (4 × 64-bit slots / iter).
#[cfg(all(
    target_arch = "powerpc64",
    target_os = "linux",
    target_pointer_width = "64",
    not(miri)
))]
unsafe fn scan_ref_slots_vmx(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    #[repr(C, align(16))]
    struct VmxAligned32([u64; 4]);

    let mut i = 0usize;
    while i + 4 <= len {
        // SAFETY: `i + 4 <= len`.
        let buf = VmxAligned32(unsafe { snapshot_atomic_ptrs::<4>(slots.add(i)) });
        let mut cr_val: u64;
        // SAFETY: `buf` is 16-byte aligned (32 bytes = 2 VMX vectors). `vor` collapses all 4
        // 64-bit pointers into one 128-bit vector and `vcmpequw.` tests all-zero in 1 cycle.
        // `off` uses `reg_nonzero` because Power ISA `lvx` treats `rA == 0` as literal `0`.
        unsafe {
            std::arch::asm!(
                ".machine push",
                ".machine altivec",
                "li {off}, 16",
                "lvx 0, 0, {ptr}",
                "lvx 1, {off}, {ptr}",
                "vor 2, 0, 1",
                "vxor 3, 3, 3",
                "vcmpequw. 4, 2, 3",
                "mfcr {cr}",
                ".machine pop",
                ptr = in(reg) buf.0.as_ptr(),
                off = out(reg_nonzero) _,
                cr = out(reg) cr_val,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _,
                out("cr6") _,
                options(nostack, readonly),
            );
        }
        if (cr_val & (1 << 7)) == 0 {
            for (lane, &slot_val) in buf.0.iter().enumerate() {
                if slot_val != 0 {
                    // SAFETY: `i + lane < len`.
                    let child = unsafe { (&*slots.add(i + lane)).load(Ordering::Acquire) };
                    if !child.is_null() {
                        on_non_null(child);
                    }
                }
            }
        }
        i += 4;
    }
    while i < len {
        // SAFETY: `i < len`.
        let child = unsafe { (&*slots.add(i)).load(Ordering::Acquire) };
        if !child.is_null() {
            on_non_null(child);
        }
        i += 1;
    }
}

/// `PlayStation` 2 R5900 128-bit MMI Green Tea bitmap diff (`out = seen & !scanned`).
/// Emits raw TX79/R5900 instruction words (`lq`/`sq`/`pnor`/`pand`/`por`/`pxor`) so standard
/// MIPS-III toolchains assemble them cleanly without requiring `-march=r5900` in LLVM.
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[inline(never)]
unsafe fn page_bitmap_diff_r5900_mmi(
    seen: &[u64; 8],
    scanned: &[u64; 8],
    out: &mut [u64; 8],
) -> bool {
    let s = MmiAligned64(*seen);
    let c = MmiAligned64(*scanned);
    let mut o = MmiAligned64([0u64; 8]);
    let mut acc_buf = MmiAligned16([0u8; 16]);
    // SAFETY: `s`, `c`, `o`, `acc_buf` are 16-byte aligned; R5900 MMI verified at runtime.
    // Registers: $4=s_ptr, $5=c_ptr, $6=o_ptr, $7=acc_ptr, $8-$12=128-bit scratch.
    unsafe {
        std::arch::asm!(
            ".word 0x718c64c9", // pxor $12, $12, $12  (acc = 0)
            ".word 0x78880000", // lq   $8,  0($4)
            ".word 0x78a90000", // lq   $9,  0($5)
            ".word 0x71204ce9", // pnor $9,  $9,  $0   (~c)
            ".word 0x71095489", // pand $10, $8,  $9   (s & ~c)
            ".word 0x7cca0000", // sq   $10, 0($6)
            ".word 0x718a64a9", // por  $12, $12, $10
            ".word 0x78880010", // lq   $8,  16($4)
            ".word 0x78a90010", // lq   $9,  16($5)
            ".word 0x71204ce9", // pnor $9,  $9,  $0
            ".word 0x71095489", // pand $10, $8,  $9
            ".word 0x7cca0010", // sq   $10, 16($6)
            ".word 0x718a64a9", // por  $12, $12, $10
            ".word 0x78880020", // lq   $8,  32($4)
            ".word 0x78a90020", // lq   $9,  32($5)
            ".word 0x71204ce9", // pnor $9,  $9,  $0
            ".word 0x71095489", // pand $10, $8,  $9
            ".word 0x7cca0020", // sq   $10, 32($6)
            ".word 0x718a64a9", // por  $12, $12, $10
            ".word 0x78880030", // lq   $8,  48($4)
            ".word 0x78a90030", // lq   $9,  48($5)
            ".word 0x71204ce9", // pnor $9,  $9,  $0
            ".word 0x71095489", // pand $10, $8,  $9
            ".word 0x7cca0030", // sq   $10, 48($6)
            ".word 0x718a64a9", // por  $12, $12, $10
            ".word 0x7cec0000", // sq   $12, 0($7)
            in("$4") s.0.as_ptr(),
            in("$5") c.0.as_ptr(),
            in("$6") o.0.as_mut_ptr(),
            in("$7") acc_buf.0.as_mut_ptr(),
            out("$8") _, out("$9") _, out("$10") _, out("$12") _,
            options(nostack),
        );
    }
    *out = o.0;
    let words: [u32; 4] = [
        u32::from_le_bytes([acc_buf.0[0], acc_buf.0[1], acc_buf.0[2], acc_buf.0[3]]),
        u32::from_le_bytes([acc_buf.0[4], acc_buf.0[5], acc_buf.0[6], acc_buf.0[7]]),
        u32::from_le_bytes([acc_buf.0[8], acc_buf.0[9], acc_buf.0[10], acc_buf.0[11]]),
        u32::from_le_bytes([acc_buf.0[12], acc_buf.0[13], acc_buf.0[14], acc_buf.0[15]]),
    ];
    (words[0] | words[1] | words[2] | words[3]) != 0
}

/// `PlayStation` 2 R5900 128-bit MMI sweep bitmap cleanup (`out = starts & (marks | preserve)`).
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[inline(never)]
unsafe fn sweep_bitmaps_r5900_mmi(
    starts: &[u64; 64],
    marks: &[u64; 64],
    preserve: Option<&[u64; 64]>,
    out_live: &mut [u64; 64],
) {
    #[repr(C, align(16))]
    struct MmiAligned512([u64; 64]);

    let s = MmiAligned512(*starts);
    let m = MmiAligned512(*marks);
    let p = preserve.map(|arr| MmiAligned512(*arr));
    let mut o = MmiAligned512([0u64; 64]);

    for chunk in 0..32usize {
        let idx = chunk * 2;
        if let Some(p_arr) = &p {
            // SAFETY: 16-byte aligned pointers within 512-byte buffers; R5900 MMI verified.
            unsafe {
                std::arch::asm!(
                    ".word 0x78880000", // lq   $8,  0($4)
                    ".word 0x78a90000", // lq   $9,  0($5)
                    ".word 0x78eb0000", // lq   $11, 0($7)
                    ".word 0x712b4ca9", // por  $9,  $9,  $11
                    ".word 0x71095489", // pand $10, $8,  $9
                    ".word 0x7cca0000", // sq   $10, 0($6)
                    in("$4") s.0.as_ptr().add(idx),
                    in("$5") m.0.as_ptr().add(idx),
                    in("$6") o.0.as_mut_ptr().add(idx),
                    in("$7") p_arr.0.as_ptr().add(idx),
                    out("$8") _, out("$9") _, out("$10") _, out("$11") _,
                    options(nostack),
                );
            }
        } else {
            // SAFETY: 16-byte aligned pointers within 512-byte buffers; R5900 MMI verified.
            unsafe {
                std::arch::asm!(
                    ".word 0x78880000", // lq   $8,  0($4)
                    ".word 0x78a90000", // lq   $9,  0($5)
                    ".word 0x71095489", // pand $10, $8,  $9
                    ".word 0x7cca0000", // sq   $10, 0($6)
                    in("$4") s.0.as_ptr().add(idx),
                    in("$5") m.0.as_ptr().add(idx),
                    in("$6") o.0.as_mut_ptr().add(idx),
                    out("$8") _, out("$9") _, out("$10") _,
                    options(nostack),
                );
            }
        }
    }
    *out_live = o.0;
}

/// `PlayStation` 2 R5900 128-bit MMI bulk dirty-card scanner (16 cards per quadword `pxor`).
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    not(miri)
))]
#[inline(never)]
unsafe fn visit_dirty_cards_r5900_mmi(
    cards: *const AtomicU8,
    len: usize,
    clean_byte: u8,
    on_dirty: &mut impl FnMut(usize),
) {
    let clean_vec = MmiAligned16([clean_byte; 16]);
    let mut diff_buf = MmiAligned16([0u8; 16]);
    let mut i = 0usize;
    while i + 16 <= len {
        // SAFETY: `i + 16 <= len`.
        let buf = MmiAligned16(unsafe { snapshot_atomic_cards::<16>(cards.add(i)) });
        // SAFETY: `buf`, `clean_vec`, `diff_buf` are 16-byte aligned; R5900 MMI verified.
        unsafe {
            std::arch::asm!(
                ".word 0x78880000", // lq   $8,  0($4)
                ".word 0x78a90000", // lq   $9,  0($5)
                ".word 0x710954c9", // pxor $10, $8,  $9
                ".word 0x7cca0000", // sq   $10, 0($6)
                in("$4") buf.0.as_ptr(),
                in("$5") clean_vec.0.as_ptr(),
                in("$6") diff_buf.0.as_mut_ptr(),
                out("$8") _, out("$9") _, out("$10") _,
                options(nostack),
            );
        }
        let any_dirty =
            u32::from_le_bytes([diff_buf.0[0], diff_buf.0[1], diff_buf.0[2], diff_buf.0[3]])
                | u32::from_le_bytes([diff_buf.0[4], diff_buf.0[5], diff_buf.0[6], diff_buf.0[7]])
                | u32::from_le_bytes([
                    diff_buf.0[8],
                    diff_buf.0[9],
                    diff_buf.0[10],
                    diff_buf.0[11],
                ])
                | u32::from_le_bytes([
                    diff_buf.0[12],
                    diff_buf.0[13],
                    diff_buf.0[14],
                    diff_buf.0[15],
                ]);
        if any_dirty != 0 {
            std::sync::atomic::fence(Ordering::Acquire);
            for off in 0..16 {
                // SAFETY: `i + off < len`.
                if unsafe { (&*cards.add(i + off)).load(Ordering::Acquire) } != clean_byte {
                    on_dirty(i + off);
                }
            }
        }
        i += 16;
    }
    if i < len {
        // SAFETY: `i < len`.
        unsafe {
            visit_dirty_cards_scalar(cards.add(i), len - i, clean_byte, &mut |rel| {
                on_dirty(i + rel);
            });
        }
    }
}

/// `PlayStation` 2 R5900 128-bit MMI non-null reference slot scanner (8 × 32-bit pointers / iter).
#[cfg(all(
    target_arch = "mips",
    target_endian = "little",
    target_os = "linux",
    target_pointer_width = "32",
    not(miri)
))]
#[inline(never)]
unsafe fn scan_ref_slots_r5900_mmi(
    slots: *const AtomicPtr<ObjectHeader>,
    len: usize,
    on_non_null: &mut impl FnMut(*mut ObjectHeader),
) {
    let mut or_buf = MmiAligned16([0u8; 16]);
    let mut i = 0usize;
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len`.
        let buf = MmiAligned32(std::array::from_fn(|k| unsafe {
            (&*slots.add(i + k)).load(Ordering::Relaxed).addr()
        }));
        // SAFETY: `buf` (32 B = 2 quadwords) and `or_buf` (16 B) are 16-byte aligned.
        unsafe {
            std::arch::asm!(
                ".word 0x78880000", // lq  $8,  0($4)
                ".word 0x78890010", // lq  $9,  16($4)
                ".word 0x710954a9", // por $10, $8,  $9
                ".word 0x7cca0000", // sq  $10, 0($6)
                in("$4") buf.0.as_ptr(),
                in("$6") or_buf.0.as_mut_ptr(),
                out("$8") _, out("$9") _, out("$10") _,
                options(nostack),
            );
        }
        let any_non_null = u32::from_le_bytes([or_buf.0[0], or_buf.0[1], or_buf.0[2], or_buf.0[3]])
            | u32::from_le_bytes([or_buf.0[4], or_buf.0[5], or_buf.0[6], or_buf.0[7]])
            | u32::from_le_bytes([or_buf.0[8], or_buf.0[9], or_buf.0[10], or_buf.0[11]])
            | u32::from_le_bytes([or_buf.0[12], or_buf.0[13], or_buf.0[14], or_buf.0[15]]);
        if any_non_null != 0 {
            for (lane, &slot_val) in buf.0.iter().enumerate() {
                if slot_val != 0 {
                    // SAFETY: `i + lane < len`.
                    let child = unsafe { (&*slots.add(i + lane)).load(Ordering::Acquire) };
                    if !child.is_null() {
                        on_non_null(child);
                    }
                }
            }
        }
        i += 8;
    }
    if i < len {
        // SAFETY: `i < len`.
        unsafe {
            scan_ref_slots_scalar(slots.add(i), len - i, on_non_null);
        }
    }
}

/// Scans an instance's payload using its precomputed 64-word inline pointer bitmap
/// (`bit k == 1` iff `payload + k * size_of::<HeapRef>()` holds a traceable strong reference).
///
/// Exploits Java's reference-first field packing (`InstanceLayout`): when the low `N >= 4`
/// bits of `ref_word_bitmap` form a contiguous prefix (the common case for classes with
/// multiple reference fields), dispatches directly to [`scan_ref_slots`] for SIMD filtering
/// before walking any remaining sparse high bits via `trailing_zeros()`.
///
/// # Safety
/// Every set bit `k` in `ref_word_bitmap` must identify a valid aligned `AtomicPtr<ObjectHeader>`
/// at `payload_words.add(k)`.
#[inline]
pub(crate) unsafe fn scan_instance_ref_bitmap(
    payload_words: *const AtomicPtr<ObjectHeader>,
    mut ref_word_bitmap: u64,
    mut on_non_null: impl FnMut(*mut ObjectHeader),
) {
    // Fast SIMD path for contiguous leading reference prefix (`>= 4` packed ref fields).
    let leading_ones = ref_word_bitmap.trailing_ones() as usize;
    if leading_ones >= 4 {
        // SAFETY: bits `0..leading_ones` are all set in `ref_word_bitmap`.
        unsafe {
            scan_ref_slots(payload_words, leading_ones, &mut on_non_null);
        }
        if leading_ones == 64 {
            return;
        }
        ref_word_bitmap &= !((1u64 << leading_ones) - 1);
    }
    while ref_word_bitmap != 0 {
        let word_idx = ref_word_bitmap.trailing_zeros() as usize;
        ref_word_bitmap &= ref_word_bitmap - 1;
        // SAFETY: `word_idx` is a validated reference field word slot.
        let child = unsafe { (&*payload_words.add(word_idx)).load(Ordering::Acquire) };
        if !child.is_null() {
            on_non_null(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_bitmap_diff_matches_scalar_reference() {
        let patterns: [([u64; 8], [u64; 8]); 4] = [
            ([0; 8], [0; 8]),
            ([u64::MAX; 8], [u64::MAX; 8]),
            (
                [1, 0, 0xF0F0, 0xAAAA_5555, 0, 1 << 63, 0xFF, 0x1234],
                [1, 0, 0x00F0, 0x0000_5555, 0, 0, 0xFF, 0x0200],
            ),
            ([0, 0, 0, 0, 0, 0, 0, 1 << 63], [0; 8]),
        ];
        for (seen, scanned) in patterns {
            let mut out_simd = [0u64; 8];
            let mut out_scalar = [0u64; 8];
            let any_simd = page_bitmap_diff(&seen, &scanned, &mut out_simd);
            let any_scalar = page_bitmap_diff_scalar(&seen, &scanned, &mut out_scalar);
            assert_eq!(any_simd, any_scalar);
            assert_eq!(out_simd, out_scalar);
        }
    }

    #[test]
    fn sweep_bitmaps_matches_scalar_reference_with_and_without_preserve() {
        let starts: [u64; 64] =
            std::array::from_fn(|i| (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let marks: [u64; 64] =
            std::array::from_fn(|i| (i as u64).wrapping_mul(0x517C_C1B7_2722_0A95));
        let preserve: [u64; 64] =
            std::array::from_fn(|i| if i % 3 == 0 { 0xFFFF_0000_FFFF_0000 } else { 0 });

        for opt in [None, Some(&preserve)] {
            let mut out_simd = [0u64; 64];
            let mut out_scalar = [0u64; 64];
            sweep_bitmaps_compute(&starts, &marks, opt, &mut out_simd);
            sweep_bitmaps_scalar(&starts, &marks, opt, &mut out_scalar);
            assert_eq!(out_simd, out_scalar);
        }
    }

    #[test]
    fn dirty_card_scan_matches_scalar_across_lengths_and_positions() {
        for len in [0usize, 1, 7, 8, 15, 16, 31, 32, 63, 64, 128, 137] {
            let cards: Vec<AtomicU8> = (0..len)
                .map(|i| {
                    let dirty = i == 0 || i + 1 == len || i % 17 == 5 || i == 63 || i == 64;
                    AtomicU8::new(u8::from(!dirty))
                })
                .collect();
            let mut simd_hits = Vec::new();
            let mut scalar_hits = Vec::new();
            // SAFETY: `cards` has `len` valid contiguous `AtomicU8` elements.
            unsafe {
                visit_dirty_cards(cards.as_ptr(), len, 1, |idx| simd_hits.push(idx));
                visit_dirty_cards_scalar(cards.as_ptr(), len, 1, &mut |idx| scalar_hits.push(idx));
            }
            assert_eq!(simd_hits, scalar_hits, "mismatch at len={len}");
        }
    }

    #[test]
    fn ref_slot_scan_and_instance_bitmap_match_scalar() {
        let fake_objs = [0u128; 20];
        let base_ptr = fake_objs.as_ptr();
        let slots: Vec<AtomicPtr<ObjectHeader>> = (0..19usize)
            .map(|i| {
                if i % 3 == 1 || i == 18 {
                    // SAFETY: `i < fake_objs.len()` and `u128` has 16-byte alignment matching `ObjectHeader`.
                    let ptr = unsafe { base_ptr.add(i).cast_mut().cast::<ObjectHeader>() };
                    AtomicPtr::new(ptr)
                } else {
                    AtomicPtr::new(std::ptr::null_mut())
                }
            })
            .collect();

        for len in [0usize, 1, 2, 3, 4, 7, 8, 9, 15, 19] {
            let mut simd_out = Vec::new();
            let mut scalar_out = Vec::new();
            // SAFETY: `len <= slots.len()`.
            unsafe {
                scan_ref_slots(slots.as_ptr(), len, |p| simd_out.push(p as usize));
                scan_ref_slots_scalar(slots.as_ptr(), len, &mut |p| scalar_out.push(p as usize));
            }
            assert_eq!(simd_out, scalar_out, "mismatch at len={len}");
        }

        // Instance bitmap test (contiguous prefix of 6 fields + sparse high bit at 18).
        let bitmap: u64 = 0b0011_1111 | (1u64 << 18);
        let mut found = Vec::new();
        // SAFETY: all set bits in `bitmap` are `< slots.len()`.
        unsafe {
            scan_instance_ref_bitmap(slots.as_ptr(), bitmap, |p| found.push(p as usize));
        }
        let expected: Vec<usize> = [1usize, 4, 18]
            .into_iter()
            .filter_map(|idx| slots.get(idx).map(|s| s.load(Ordering::Relaxed) as usize))
            .collect();
        assert_eq!(found, expected);

        // All 64 bits set hits `leading_ones == 64` early return.
        let big_objs = [0u128; 64];
        let big_base = big_objs.as_ptr();
        let big_slots: Vec<AtomicPtr<ObjectHeader>> = (0..64usize)
            .map(|i| {
                if i % 16 == 0 {
                    // SAFETY: `i < big_objs.len()` and `u128` has 16-byte alignment.
                    let ptr = unsafe { big_base.add(i).cast_mut().cast::<ObjectHeader>() };
                    AtomicPtr::new(ptr)
                } else {
                    AtomicPtr::new(std::ptr::null_mut())
                }
            })
            .collect();
        let mut all64_found = Vec::new();
        // SAFETY: `big_slots` has 64 valid slots matching all 64 bits of `u64::MAX`.
        unsafe {
            scan_instance_ref_bitmap(big_slots.as_ptr(), u64::MAX, |p| {
                all64_found.push(p as usize);
            });
        }
        assert_eq!(all64_found.len(), 4);
    }

    #[cfg(all(target_arch = "x86_64", not(miri)))]
    #[test]
    fn x86_sse2_helpers_match_scalar_reference() {
        // SSE2 is baseline on all x86_64 CPUs.
        let patterns: [([u64; 8], [u64; 8]); 3] = [
            ([0; 8], [0; 8]),
            ([u64::MAX; 8], [u64::MAX; 8]),
            (
                [1, 0, 0xF0F0, 0xAAAA_5555, 0, 1 << 63, 0xFF, 0x1234],
                [1, 0, 0x00F0, 0x0000_5555, 0, 0, 0xFF, 0x0200],
            ),
        ];
        for (seen, scanned) in patterns {
            let mut out_sse2 = [0u64; 8];
            let mut out_scalar = [0u64; 8];
            // SAFETY: SSE2 is guaranteed on x86_64.
            let any_sse2 = unsafe { page_bitmap_diff_sse2(&seen, &scanned, &mut out_sse2) };
            let any_scalar = page_bitmap_diff_scalar(&seen, &scanned, &mut out_scalar);
            assert_eq!(any_sse2, any_scalar);
            assert_eq!(out_sse2, out_scalar);
        }

        for len in [0usize, 1, 15, 16, 17, 32, 47] {
            let cards: Vec<AtomicU8> = (0..len)
                .map(|i| {
                    let dirty = i == 0 || i + 1 == len || i == 15 || i == 16 || i % 11 == 3;
                    AtomicU8::new(u8::from(!dirty))
                })
                .collect();
            let mut sse2_hits = Vec::new();
            let mut scalar_hits = Vec::new();
            // SAFETY: SSE2 is baseline on x86_64 and `cards` has `len` elements.
            unsafe {
                visit_dirty_cards_sse2(cards.as_ptr(), len, 1, &mut |idx| sse2_hits.push(idx));
                visit_dirty_cards_scalar(cards.as_ptr(), len, 1, &mut |idx| scalar_hits.push(idx));
            }
            assert_eq!(sse2_hits, scalar_hits, "sse2 dirty card mismatch at {len}");
        }

        #[cfg(target_pointer_width = "64")]
        {
            let fake_objs = [0u128; 10];
            let base_ptr = fake_objs.as_ptr();
            let slots: Vec<AtomicPtr<ObjectHeader>> = (0..9usize)
                .map(|i| {
                    if matches!(i, 0 | 3 | 4 | 5 | 8) {
                        // SAFETY: `i < fake_objs.len()` and `u128` has 16-byte alignment.
                        let ptr = unsafe { base_ptr.add(i).cast_mut().cast::<ObjectHeader>() };
                        AtomicPtr::new(ptr)
                    } else {
                        AtomicPtr::new(std::ptr::null_mut())
                    }
                })
                .collect();
            for len in [0usize, 1, 2, 3, 4, 5, 8, 9] {
                let mut sse2_out = Vec::new();
                let mut scalar_out = Vec::new();
                // SAFETY: SSE2 is baseline on x86_64 and `len <= slots.len()`.
                unsafe {
                    scan_ref_slots_sse2(slots.as_ptr(), len, &mut |p| sse2_out.push(p as usize));
                    scan_ref_slots_scalar(slots.as_ptr(), len, &mut |p| {
                        scalar_out.push(p as usize);
                    });
                }
                assert_eq!(sse2_out, scalar_out, "sse2 ref slot mismatch at {len}");
            }
        }

        // Sweep bitmaps scalar & AVX2 (with preserve = None and Some).
        let starts = [0xFFFF_0000_FFFF_0000u64; 64];
        let marks = [0x00FF_00FF_00FF_00FFu64; 64];
        let preserve = [0xF000_0000_0000_000Fu64; 64];
        let mut out_scalar = [0u64; 64];
        sweep_bitmaps_scalar(&starts, &marks, None, &mut out_scalar);

        // AVX2 variants when supported by host CPU.
        if std::arch::is_x86_feature_detected!("avx2") {
            let mut out_avx2 = [0u64; 64];
            // SAFETY: AVX2 support verified above.
            unsafe {
                sweep_bitmaps_avx2(&starts, &marks, None, &mut out_avx2);
            }
            assert_eq!(out_avx2, out_scalar);
            sweep_bitmaps_scalar(&starts, &marks, Some(&preserve), &mut out_scalar);
            // SAFETY: AVX2 support verified above.
            unsafe {
                sweep_bitmaps_avx2(&starts, &marks, Some(&preserve), &mut out_avx2);
            }
            assert_eq!(out_avx2, out_scalar);
            let cards: Vec<AtomicU8> = (0..37usize)
                .map(|i| AtomicU8::new(u8::from(i != 5 && i != 35)))
                .collect();
            let mut avx2_hits = Vec::new();
            // SAFETY: AVX2 support verified above and `cards.len() == 37`.
            unsafe {
                visit_dirty_cards_avx2(cards.as_ptr(), cards.len(), 1, &mut |idx| {
                    avx2_hits.push(idx);
                });
            }
            assert_eq!(avx2_hits, vec![5, 35]);
        }
    }
}
