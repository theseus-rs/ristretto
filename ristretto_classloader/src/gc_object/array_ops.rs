//! Lock-free array copy, byte-level CAS, and ordered array element operations on `GcObject`.

use super::wrappers::write_ref_elem_with_foreign_ordered;
use super::{FlatReference, GcObject, primitive_array_element_size};
use crate::Error::InvalidValueType;
use crate::{Result, Value};
use portable_atomic::{
    AtomicI8, AtomicI16, AtomicI32, AtomicI64, AtomicU8, AtomicU16, AtomicU32, AtomicU64,
};
use ristretto_gc::{
    FlatObjectKind, HEADER_SIZE, HeapRef, ObjectHeader, TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY,
    TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY,
    TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::sync::atomic::{AtomicPtr, Ordering};

/// Copies `byte_len` bytes between shared primitive array payloads or live native buffers using
/// `Ordering::Relaxed` hardware atomics.
///
/// Eliminates Rust data-race UB while preserving JMM / `Unsafe.copyMemory` element atomicity
/// (`elem_size` in `{1, 2, 4, 8}`), overlapping copy semantics (`copy_backward`), and bulk
/// word-aligned copy throughput.
///
/// # Safety
/// - `src` and `dst` must point to valid readable/writable memory of at least `byte_len` bytes.
/// - `src`, `dst`, and `byte_len` must all be multiples of `elem_size` (`1`, `2`, `4`, or `8`).
/// - If `src` and `dst` overlap with `dst > src`, `copy_backward` must be `true`.
#[expect(
    clippy::too_many_lines,
    reason = "handles aligned forward/backward word copies, unaligned byte shift-copy, and tail loops inline"
)]
pub unsafe fn atomic_copy_prim_bytes_relaxed(
    src: *const u8,
    dst: *mut u8,
    byte_len: usize,
    elem_size: usize,
    copy_backward: bool,
) {
    #[inline]
    unsafe fn copy_unit(src: *const u8, dst: *mut u8, width: usize) {
        match width {
            8 => {
                // SAFETY: caller guarantees 8-byte alignment and in-bounds pointers.
                let v = unsafe { (&*src.cast::<AtomicU64>()).load(Ordering::Relaxed) };
                // SAFETY: caller guarantees 8-byte alignment and in-bounds pointers.
                unsafe {
                    (&*dst.cast::<AtomicU64>()).store(v, Ordering::Relaxed);
                }
            }
            4 => {
                // SAFETY: caller guarantees 4-byte alignment and in-bounds pointers.
                let v = unsafe { (&*src.cast::<AtomicU32>()).load(Ordering::Relaxed) };
                // SAFETY: caller guarantees 4-byte alignment and in-bounds pointers.
                unsafe {
                    (&*dst.cast::<AtomicU32>()).store(v, Ordering::Relaxed);
                }
            }
            2 => {
                // SAFETY: caller guarantees 2-byte alignment and in-bounds pointers.
                let v = unsafe { (&*src.cast::<AtomicU16>()).load(Ordering::Relaxed) };
                // SAFETY: caller guarantees 2-byte alignment and in-bounds pointers.
                unsafe {
                    (&*dst.cast::<AtomicU16>()).store(v, Ordering::Relaxed);
                }
            }
            _ => {
                // SAFETY: caller guarantees in-bounds byte pointers.
                let v = unsafe { (&*src.cast::<AtomicU8>()).load(Ordering::Relaxed) };
                // SAFETY: caller guarantees in-bounds byte pointers.
                unsafe {
                    (&*dst.cast::<AtomicU8>()).store(v, Ordering::Relaxed);
                }
            }
        }
    }

    if byte_len == 0 {
        return;
    }

    let src_addr = src as usize;
    let dst_addr = dst as usize;

    // Fast path for unaligned forward byte[]/boolean[] copies (common in LZ4 decompression and
    // ByteBuffer reads): align `dst` to 8 bytes, then stream naturally-aligned `AtomicU64` loads
    // from `src` shifted and merged into naturally-aligned `AtomicU64` stores into `dst`.
    #[cfg(target_endian = "little")]
    if elem_size == 1 && !copy_backward && byte_len >= 24 && (src_addr & 7) != (dst_addr & 7) {
        let mut pos = 0usize;
        while (dst_addr.wrapping_add(pos) & 7) != 0 {
            // SAFETY: `pos < 8 < byte_len`.
            unsafe {
                copy_unit(src.add(pos), dst.add(pos), 1);
            }
            pos += 1;
        }
        // Now `dst + pos` is 8-byte aligned and `src + pos` has non-zero alignment `skew` in 1..=7.
        let skew = src_addr.wrapping_add(pos) & 7;
        #[expect(clippy::cast_possible_truncation, reason = "skew is in 1..=7")]
        let shift_lo = (skew * 8) as u32;
        let shift_hi = 64 - shift_lo;
        // Advance 8 bytes if `pos < skew` so `src + pos - skew >= src` without underflow.
        if pos < skew && pos + 8 <= byte_len {
            for _ in 0..8 {
                // SAFETY: `pos < byte_len`.
                unsafe {
                    copy_unit(src.add(pos), dst.add(pos), 1);
                }
                pos += 1;
            }
        }
        let max_pos = byte_len.saturating_sub(8 - skew);
        if pos >= skew && pos + 8 <= max_pos {
            // SAFETY: `pos >= skew`, so `src + (pos - skew) >= src` and is 8-byte aligned.
            let mut s_aligned = unsafe { src.add(pos - skew) };
            // SAFETY: `s_aligned >= src` and `s_aligned + 8 <= src + byte_len`, 8-byte aligned.
            let mut prev = unsafe { (&*s_aligned.cast::<AtomicU64>()).load(Ordering::Relaxed) };
            while pos + 8 <= max_pos {
                // SAFETY: `s_aligned + 8` is 8-byte aligned and `<= src + byte_len - 8`.
                let next =
                    unsafe { (&*s_aligned.add(8).cast::<AtomicU64>()).load(Ordering::Relaxed) };
                let merged = (prev >> shift_lo) | (next << shift_hi);
                // SAFETY: `dst + pos` is 8-byte aligned and `pos + 8 <= byte_len`.
                unsafe {
                    (&*dst.add(pos).cast::<AtomicU64>()).store(merged, Ordering::Relaxed);
                }
                prev = next;
                // SAFETY: stays within `src..=src + byte_len`.
                s_aligned = unsafe { s_aligned.add(8) };
                pos += 8;
            }
        }
        while pos < byte_len {
            // SAFETY: `pos < byte_len`.
            unsafe {
                copy_unit(src.add(pos), dst.add(pos), 1);
            }
            pos += 1;
        }
        return;
    }

    let bulk_width = if byte_len >= 8 && (src_addr & 7) == (dst_addr & 7) {
        8
    } else if byte_len >= 4 && elem_size <= 4 && (src_addr & 3) == (dst_addr & 3) {
        4
    } else if byte_len >= 2 && elem_size <= 2 && (src_addr & 1) == (dst_addr & 1) {
        2
    } else {
        elem_size
    };
    let bulk_mask = bulk_width - 1;

    if copy_backward {
        let mut rem = byte_len;
        while rem > 0 && ((src_addr.wrapping_add(rem)) & bulk_mask) != 0 {
            rem -= elem_size;
            // SAFETY: `rem + elem_size <= byte_len`, `elem_size`-aligned.
            unsafe {
                copy_unit(src.add(rem), dst.add(rem), elem_size);
            }
        }
        while rem >= bulk_width {
            rem -= bulk_width;
            // SAFETY: `rem + bulk_width <= byte_len`, both `src + rem` and `dst + rem` are
            // `bulk_width`-aligned because `(src_addr & bulk_mask) == (dst_addr & bulk_mask)`.
            unsafe {
                copy_unit(src.add(rem), dst.add(rem), bulk_width);
            }
        }
        while rem > 0 {
            rem -= elem_size;
            // SAFETY: `rem + elem_size <= byte_len`, `elem_size`-aligned.
            unsafe {
                copy_unit(src.add(rem), dst.add(rem), elem_size);
            }
        }
    } else {
        let mut pos = 0;
        while pos < byte_len && ((src_addr.wrapping_add(pos)) & bulk_mask) != 0 {
            // SAFETY: `pos + elem_size <= byte_len`, `elem_size`-aligned.
            unsafe {
                copy_unit(src.add(pos), dst.add(pos), elem_size);
            }
            pos += elem_size;
        }
        while pos + bulk_width <= byte_len {
            // SAFETY: `pos + bulk_width <= byte_len`, both `src + pos` and `dst + pos` are
            // `bulk_width`-aligned because `(src_addr & bulk_mask) == (dst_addr & bulk_mask)`.
            unsafe {
                copy_unit(src.add(pos), dst.add(pos), bulk_width);
            }
            pos += bulk_width;
        }
        while pos < byte_len {
            // SAFETY: `pos + elem_size <= byte_len`, `elem_size`-aligned.
            unsafe {
                copy_unit(src.add(pos), dst.add(pos), elem_size);
            }
            pos += elem_size;
        }
    }
}

#[expect(
    clippy::indexing_slicing,
    reason = "masked stripe index 0..64 is statically in-bounds"
)]
fn primitive_array_stripe_lock(header: *mut ObjectHeader) -> std::sync::MutexGuard<'static, ()> {
    static STRIPED: std::sync::OnceLock<[std::sync::Mutex<()>; 64]> = std::sync::OnceLock::new();
    let locks = STRIPED.get_or_init(|| std::array::from_fn(|_| std::sync::Mutex::new(())));
    let stripe = ((header as usize) >> 4) & 63;
    locks[stripe]
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Copies `length` primitive array elements directly between live flat Immix array headers
/// without allocating temporary GC root slots.
///
/// # Safety
/// - `src_header` and `dst_header` must be live flat primitive arrays with matching element width
///   `elem_size` (`1`, `2`, `4`, or `8`), rooted by the caller for the duration of the call.
/// - `src_pos + length <= src.len` and `dst_pos + length <= dst.len`.
#[inline]
pub unsafe fn flat_arraycopy_prim_raw(
    src_header: *mut ObjectHeader,
    src_pos: usize,
    dst_header: *mut ObjectHeader,
    dst_pos: usize,
    length: usize,
    elem_size: usize,
) {
    if length == 0 || (src_header == dst_header && src_pos == dst_pos) {
        return;
    }
    let byte_len = length.saturating_mul(elem_size);
    let copy_backward = src_header == dst_header && dst_pos > src_pos;
    // SAFETY: caller verified bounds and element size; `atomic_copy_prim_bytes_relaxed` handles
    // overlapping same-array copies via `copy_backward` using `Relaxed` hardware atomics.
    unsafe {
        let src_ptr = ObjectHeader::payload_ptr(src_header).add(src_pos * elem_size);
        let dst_ptr = ObjectHeader::payload_ptr(dst_header).add(dst_pos * elem_size);
        atomic_copy_prim_bytes_relaxed(src_ptr, dst_ptr, byte_len, elem_size, copy_backward);
    }
}

/// Copies `length` reference array elements directly between live flat Immix reference array
/// headers with full SATB pre-write and card-table range barriers, without allocating temporary
/// GC root slots.
///
/// # Safety
/// - `src_header` and `dst_header` must be live flat reference arrays (`FlatObjectKind::ReferenceArray`)
///   rooted by the caller for the duration of the call, and all copied elements must be type-compatible
///   with `dst_header`.
/// - `src_pos + length <= src.len` and `dst_pos + length <= dst.len`.
pub unsafe fn flat_arraycopy_ref_raw(
    gc: &ristretto_gc::GarbageCollector,
    src_header: *mut ObjectHeader,
    src_pos: usize,
    dst_header: *mut ObjectHeader,
    dst_pos: usize,
    length: usize,
) {
    if length == 0 || (src_header == dst_header && src_pos == dst_pos) {
        return;
    }
    let satb = gc.satb_is_active();
    let src_base = ObjectHeader::payload_ptr(src_header).cast::<AtomicPtr<ObjectHeader>>();
    let dst_base = ObjectHeader::payload_ptr(dst_header).cast::<AtomicPtr<ObjectHeader>>();
    let copy_backward = src_header == dst_header && dst_pos > src_pos;
    if copy_backward {
        for offset in (0..length).rev() {
            // SAFETY: caller verified bounds.
            let val = unsafe { (&*src_base.add(src_pos + offset)).load(Ordering::Acquire) };
            // SAFETY: caller verified bounds.
            let dst_slot = unsafe { &*dst_base.add(dst_pos + offset) };
            if satb {
                let old = dst_slot.swap(val, Ordering::AcqRel);
                if !old.is_null() {
                    gc.write_barrier_ref(HeapRef(dst_header), 0, HeapRef(old));
                }
            } else {
                dst_slot.store(val, Ordering::Release);
            }
        }
    } else {
        for offset in 0..length {
            // SAFETY: caller verified bounds.
            let val = unsafe { (&*src_base.add(src_pos + offset)).load(Ordering::Acquire) };
            // SAFETY: caller verified bounds.
            let dst_slot = unsafe { &*dst_base.add(dst_pos + offset) };
            if satb {
                let old = dst_slot.swap(val, Ordering::AcqRel);
                if !old.is_null() {
                    gc.write_barrier_ref(HeapRef(dst_header), 0, HeapRef(old));
                }
            } else {
                dst_slot.store(val, Ordering::Release);
            }
        }
    }
    let start_off = HEADER_SIZE + dst_pos * size_of::<HeapRef>();
    let end_off = HEADER_SIZE + (dst_pos + length) * size_of::<HeapRef>();
    // SAFETY: caller keeps `dst_header` rooted and live.
    unsafe {
        gc.write_barrier_range(dst_header, start_off, end_off);
    }
}

/// Non-generic slice implementation of hardware atomic byte-range CAS on a contiguous flat payload.
///
/// # Safety
/// - `header` must be a live rooted flat object header whose payload starting at `base` spans at
///   least `byte_len` bytes, and `[start, start + out.len())` (when in bounds) must not overlap GC
///   reference slots.
/// - `expected.len() == out.len()` and `replacement.len() == out.len()`.
#[expect(
    clippy::indexing_slicing,
    clippy::missing_asserts_for_indexing,
    reason = "match arm `n` guarantees slice length is exactly 1, 2, 4, or 8"
)]
unsafe fn compare_exchange_payload_bytes_slice(
    header: *mut ObjectHeader,
    base: *mut u8,
    start: usize,
    byte_len: usize,
    expected: &[u8],
    replacement: &[u8],
    out: &mut [u8],
) {
    let n = out.len();
    if start.saturating_add(n) <= byte_len && n.is_power_of_two() && start.is_multiple_of(n) {
        // SAFETY: `start + n <= byte_len` and naturally aligned inside 16-byte-aligned payload.
        let ptr = unsafe { base.add(start) };
        match n {
            1 => {
                // SAFETY: 1-byte aligned inside payload.
                let atom = unsafe { &*ptr.cast::<AtomicU8>() };
                let prev = match atom.compare_exchange(
                    expected[0],
                    replacement[0],
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(v) | Err(v) => v,
                };
                out[0] = prev;
                return;
            }
            2 => {
                // SAFETY: 2-byte aligned inside payload.
                let atom = unsafe { &*ptr.cast::<AtomicU16>() };
                let exp = u16::from_ne_bytes([expected[0], expected[1]]);
                let rep = u16::from_ne_bytes([replacement[0], replacement[1]]);
                let prev = match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(v) | Err(v) => v,
                };
                out.copy_from_slice(&prev.to_ne_bytes());
                return;
            }
            4 => {
                // SAFETY: 4-byte aligned inside payload.
                let atom = unsafe { &*ptr.cast::<AtomicU32>() };
                let exp = u32::from_ne_bytes([expected[0], expected[1], expected[2], expected[3]]);
                let rep = u32::from_ne_bytes([
                    replacement[0],
                    replacement[1],
                    replacement[2],
                    replacement[3],
                ]);
                let prev = match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(v) | Err(v) => v,
                };
                out.copy_from_slice(&prev.to_ne_bytes());
                return;
            }
            8 => {
                // SAFETY: 8-byte aligned inside payload.
                let atom = unsafe { &*ptr.cast::<AtomicU64>() };
                let exp = u64::from_ne_bytes([
                    expected[0],
                    expected[1],
                    expected[2],
                    expected[3],
                    expected[4],
                    expected[5],
                    expected[6],
                    expected[7],
                ]);
                let rep = u64::from_ne_bytes([
                    replacement[0],
                    replacement[1],
                    replacement[2],
                    replacement[3],
                    replacement[4],
                    replacement[5],
                    replacement[6],
                    replacement[7],
                ]);
                let prev = match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(v) | Err(v) => v,
                };
                out.copy_from_slice(&prev.to_ne_bytes());
                return;
            }
            _ => {}
        }
    }
    let _guard = primitive_array_stripe_lock(header);
    let count = n.min(byte_len - start);
    for (i, slot) in out.iter_mut().enumerate().take(count) {
        // SAFETY: `start + i < byte_len` inside live rooted payload.
        *slot = unsafe { (&*base.add(start + i).cast::<AtomicU8>()).load(Ordering::SeqCst) };
    }
    if out == expected {
        for (i, &byte) in replacement.iter().enumerate().take(count) {
            // SAFETY: `start + i < byte_len` inside live rooted payload.
            unsafe {
                (&*base.add(start + i).cast::<AtomicU8>()).store(byte, Ordering::SeqCst);
            }
        }
    }
}

/// Lock-free hardware atomic byte-range CAS on a contiguous flat payload (`[0, byte_len)`).
///
/// # Safety
/// `header` must be a live rooted flat object header whose payload starting at `base` spans at
/// least `byte_len` bytes, and `[start, start + N)` (when in bounds) must not overlap GC
/// reference slots.
#[inline]
pub(super) unsafe fn compare_exchange_payload_bytes<const N: usize>(
    header: *mut ObjectHeader,
    base: *mut u8,
    start: usize,
    byte_len: usize,
    expected: [u8; N],
    replacement: [u8; N],
) -> [u8; N] {
    let mut old = [0u8; N];
    // SAFETY: caller upholds header/base/byte_len invariants and all slices have length `N`.
    unsafe {
        compare_exchange_payload_bytes_slice(
            header,
            base,
            start,
            byte_len,
            &expected,
            &replacement,
            &mut old,
        );
    }
    old
}

fn primitive_array_byte_len_raw(header: *mut ObjectHeader) -> Option<usize> {
    // SAFETY: caller guarantees `header` is a live rooted flat object header.
    let type_id = unsafe { (&*header).type_id };
    let elem_size = primitive_array_element_size(type_id)?;
    // SAFETY: verified primitive array header (`aux` is immutable array length).
    let array_len = unsafe { (&*header).aux as usize };
    Some(array_len.saturating_mul(elem_size))
}

fn compare_exchange_bytes_raw_slice(
    header: *mut ObjectHeader,
    start: usize,
    expected: &[u8],
    replacement: &[u8],
    out: &mut [u8],
) -> Result<bool> {
    let Some(byte_len) = primitive_array_byte_len_raw(header) else {
        return Ok(false);
    };
    if start >= byte_len {
        return Err(InvalidValueType(
            "Unsafe atomic access outside array".to_owned(),
        ));
    }
    let base = ObjectHeader::payload_ptr(header);
    // SAFETY: `start < byte_len` inside live rooted primitive array payload.
    unsafe {
        compare_exchange_payload_bytes_slice(
            header,
            base,
            start,
            byte_len,
            expected,
            replacement,
            out,
        );
    }
    Ok(true)
}

/// Lock-free hardware atomic byte-range CAS on a live flat primitive array header.
#[inline]
pub(super) fn compare_exchange_bytes_raw<const N: usize>(
    header: *mut ObjectHeader,
    start: usize,
    expected: [u8; N],
    replacement: [u8; N],
) -> Result<Option<[u8; N]>> {
    let mut old = [0u8; N];
    if compare_exchange_bytes_raw_slice(header, start, &expected, &replacement, &mut old)? {
        Ok(Some(old))
    } else {
        Ok(None)
    }
}

/// Non-generic slice implementation of atomic ordered reads inside a flat payload.
///
/// # Safety
/// `header` must be a live rooted flat object header whose payload starting at `base` spans at
/// least `byte_len` bytes, and `start < byte_len`.
#[expect(
    clippy::indexing_slicing,
    reason = "match arm `n` guarantees slice length is exactly 1, 2, 4, or 8"
)]
unsafe fn read_payload_bytes_ordered_slice(
    header: *mut ObjectHeader,
    base: *mut u8,
    start: usize,
    byte_len: usize,
    ordering: Ordering,
    atomic_unaligned: bool,
    out: &mut [u8],
) {
    let n = out.len();
    let load_ord = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        Ordering::Acquire | Ordering::AcqRel => Ordering::Acquire,
        _ => Ordering::Relaxed,
    };
    if start.saturating_add(n) <= byte_len && n.is_power_of_two() && start.is_multiple_of(n) {
        // SAFETY: `start + n <= byte_len` and naturally aligned inside 16-byte-aligned payload.
        let ptr = unsafe { base.add(start) };
        match n {
            1 => {
                // SAFETY: 1-byte aligned inside live rooted payload.
                out[0] = unsafe { (&*ptr.cast::<AtomicU8>()).load(load_ord) };
                return;
            }
            2 => {
                // SAFETY: 2-byte aligned inside live rooted payload.
                let val = unsafe { (&*ptr.cast::<AtomicU16>()).load(load_ord) };
                out.copy_from_slice(&val.to_ne_bytes());
                return;
            }
            4 => {
                // SAFETY: 4-byte aligned inside live rooted payload.
                let val = unsafe { (&*ptr.cast::<AtomicU32>()).load(load_ord) };
                out.copy_from_slice(&val.to_ne_bytes());
                return;
            }
            8 => {
                // SAFETY: 8-byte aligned inside live rooted payload.
                let val = unsafe { (&*ptr.cast::<AtomicU64>()).load(load_ord) };
                out.copy_from_slice(&val.to_ne_bytes());
                return;
            }
            _ => {}
        }
    }
    let _guard = atomic_unaligned.then(|| primitive_array_stripe_lock(header));
    let count = n.min(byte_len - start);
    for (i, slot) in out.iter_mut().enumerate().take(count) {
        // SAFETY: `start + i < byte_len` inside live rooted payload.
        *slot = unsafe { (&*base.add(start + i).cast::<AtomicU8>()).load(load_ord) };
    }
}

/// Atomically reads `N` bytes starting at byte offset `start` inside a flat payload (`[0, byte_len)`).
///
/// # Safety
/// `header` must be a live rooted flat object header whose payload starting at `base` spans at
/// least `byte_len` bytes, and `start < byte_len`.
#[inline]
pub(super) unsafe fn read_payload_bytes_ordered<const N: usize>(
    header: *mut ObjectHeader,
    base: *mut u8,
    start: usize,
    byte_len: usize,
    ordering: Ordering,
    atomic_unaligned: bool,
) -> [u8; N] {
    let mut out = [0u8; N];
    // SAFETY: caller upholds header/base/byte_len/start invariants.
    unsafe {
        read_payload_bytes_ordered_slice(
            header,
            base,
            start,
            byte_len,
            ordering,
            atomic_unaligned,
            &mut out,
        );
    }
    out
}

fn read_primitive_bytes_ordered_raw_slice(
    header: *mut ObjectHeader,
    start: usize,
    ordering: Ordering,
    atomic_unaligned: bool,
    out: &mut [u8],
) -> Result<bool> {
    let Some(byte_len) = primitive_array_byte_len_raw(header) else {
        return Ok(false);
    };
    if start >= byte_len {
        return Err(InvalidValueType(
            "Unsafe primitive array read outside bounds".to_owned(),
        ));
    }
    let base = ObjectHeader::payload_ptr(header);
    // SAFETY: `start < byte_len` inside live rooted primitive array payload.
    unsafe {
        read_payload_bytes_ordered_slice(
            header,
            base,
            start,
            byte_len,
            ordering,
            atomic_unaligned,
            out,
        );
    }
    Ok(true)
}

/// Atomically reads `N` bytes starting at byte offset `start` of a live flat primitive array.
#[inline]
pub(super) fn read_primitive_bytes_ordered_raw<const N: usize>(
    header: *mut ObjectHeader,
    start: usize,
    ordering: Ordering,
    atomic_unaligned: bool,
) -> Result<Option<[u8; N]>> {
    let mut out = [0u8; N];
    if read_primitive_bytes_ordered_raw_slice(header, start, ordering, atomic_unaligned, &mut out)?
    {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}

/// Non-generic slice implementation of atomic ordered writes inside a flat payload.
///
/// # Safety
/// `header` must be a live rooted flat object header whose payload starting at `base` spans at
/// least `byte_len` bytes, `start + bytes.len() <= byte_len`, and `[start, start + bytes.len())`
/// must not overlap GC reference slots.
#[expect(
    clippy::indexing_slicing,
    clippy::missing_asserts_for_indexing,
    reason = "match arm `n` guarantees slice length is exactly 1, 2, 4, or 8"
)]
unsafe fn write_payload_bytes_ordered_slice(
    header: *mut ObjectHeader,
    base: *mut u8,
    start: usize,
    byte_len: usize,
    bytes: &[u8],
    ordering: Ordering,
    atomic_unaligned: bool,
) {
    let n = bytes.len();
    let store_ord = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        Ordering::Release | Ordering::AcqRel => Ordering::Release,
        _ => Ordering::Relaxed,
    };
    if n.is_power_of_two() && start.is_multiple_of(n) && start.saturating_add(n) <= byte_len {
        // SAFETY: `start + n <= byte_len` and naturally aligned inside 16-byte-aligned payload.
        let ptr = unsafe { base.add(start) };
        match n {
            1 => {
                // SAFETY: 1-byte aligned inside live rooted payload.
                unsafe {
                    (&*ptr.cast::<AtomicU8>()).store(bytes[0], store_ord);
                }
                return;
            }
            2 => {
                let val = u16::from_ne_bytes([bytes[0], bytes[1]]);
                // SAFETY: 2-byte aligned inside live rooted payload.
                unsafe {
                    (&*ptr.cast::<AtomicU16>()).store(val, store_ord);
                }
                return;
            }
            4 => {
                let val = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                // SAFETY: 4-byte aligned inside live rooted payload.
                unsafe {
                    (&*ptr.cast::<AtomicU32>()).store(val, store_ord);
                }
                return;
            }
            8 => {
                let val = u64::from_ne_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]);
                // SAFETY: 8-byte aligned inside live rooted payload.
                unsafe {
                    (&*ptr.cast::<AtomicU64>()).store(val, store_ord);
                }
                return;
            }
            _ => {}
        }
    }
    let _guard = atomic_unaligned.then(|| primitive_array_stripe_lock(header));
    for (i, &byte) in bytes.iter().enumerate() {
        // SAFETY: `start + i < byte_len` inside live rooted payload.
        unsafe {
            (&*base.add(start + i).cast::<AtomicU8>()).store(byte, store_ord);
        }
    }
}

/// Atomically writes `N` bytes starting at byte offset `start` inside a flat payload (`[0, byte_len)`).
///
/// # Safety
/// `header` must be a live rooted flat object header whose payload starting at `base` spans at
/// least `byte_len` bytes, `start + N <= byte_len`, and `[start, start + N)` must not overlap
/// GC reference slots.
#[inline]
pub(super) unsafe fn write_payload_bytes_ordered<const N: usize>(
    header: *mut ObjectHeader,
    base: *mut u8,
    start: usize,
    byte_len: usize,
    bytes: [u8; N],
    ordering: Ordering,
    atomic_unaligned: bool,
) {
    // SAFETY: caller upholds header/base/byte_len/start invariants.
    unsafe {
        write_payload_bytes_ordered_slice(
            header,
            base,
            start,
            byte_len,
            &bytes,
            ordering,
            atomic_unaligned,
        );
    }
}

fn write_primitive_bytes_ordered_raw_slice(
    header: *mut ObjectHeader,
    start: usize,
    bytes: &[u8],
    ordering: Ordering,
    atomic_unaligned: bool,
) -> Result<Option<()>> {
    let Some(byte_len) = primitive_array_byte_len_raw(header) else {
        return Ok(None);
    };
    if start
        .checked_add(bytes.len())
        .is_none_or(|end| end > byte_len)
    {
        return Err(InvalidValueType(
            "Unsafe primitive array write outside bounds".to_owned(),
        ));
    }
    let base = ObjectHeader::payload_ptr(header);
    // SAFETY: `start + bytes.len() <= byte_len` inside live rooted primitive array payload.
    unsafe {
        write_payload_bytes_ordered_slice(
            header,
            base,
            start,
            byte_len,
            bytes,
            ordering,
            atomic_unaligned,
        );
    }
    Ok(Some(()))
}

/// Atomically writes `N` bytes starting at byte offset `start` of a live flat primitive array.
#[inline]
pub(super) fn write_primitive_bytes_ordered_raw<const N: usize>(
    header: *mut ObjectHeader,
    start: usize,
    bytes: [u8; N],
    ordering: Ordering,
    atomic_unaligned: bool,
) -> Result<Option<()>> {
    write_primitive_bytes_ordered_raw_slice(header, start, &bytes, ordering, atomic_unaligned)
}

impl GcObject {
    /// Atomically reads `byte_len` bytes starting at `byte_offset` from a flat primitive array
    /// into `dst` using element-width `Ordering::Relaxed` hardware atomics.
    ///
    /// Avoids creating a Rust `&[u8]` reference over concurrently mutable Immix memory and avoids
    /// non-atomic data races / word tearing with Java bytecode accesses.
    ///
    /// # Safety
    /// - `dst` must be valid for `byte_len` writable bytes and disjoint from this object's payload.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a primitive array or the byte range is misaligned
    /// or out of bounds.
    pub unsafe fn atomic_read_primitive_bytes(
        &self,
        byte_offset: usize,
        dst: *mut u8,
        byte_len: usize,
    ) -> Result<()> {
        let Some(elem_size) = primitive_array_element_size(self.type_id()) else {
            return Err(InvalidValueType("Expected primitive array".to_owned()));
        };
        let total_bytes = self.array_length().saturating_mul(elem_size);
        let Some(end) = byte_offset.checked_add(byte_len) else {
            return Err(InvalidValueType(
                "primitive array range overflow".to_owned(),
            ));
        };
        if end > total_bytes
            || !byte_offset.is_multiple_of(elem_size)
            || !byte_len.is_multiple_of(elem_size)
        {
            return Err(InvalidValueType(
                "primitive array range out of bounds or misaligned".to_owned(),
            ));
        }
        if byte_len == 0 {
            return Ok(());
        }
        // SAFETY: `byte_offset` and `byte_len` are verified in-bounds multiples of `elem_size`,
        // Immix payloads are 8-byte aligned, and caller guarantees `dst` is writable for `byte_len`.
        let src = unsafe { ObjectHeader::payload_ptr(self.header).add(byte_offset) };
        let count = byte_len / elem_size;
        match elem_size {
            8 => {
                let src_a = src.cast::<AtomicU64>();
                let dst_p = dst.cast::<u64>();
                for i in 0..count {
                    // SAFETY: `i < count`, `src_a.add(i)` is 8-byte aligned and in bounds.
                    let val = unsafe { (&*src_a.add(i)).load(Ordering::Relaxed) };
                    // SAFETY: `dst` has `byte_len` writable bytes; unaligned write handles any C alignment.
                    unsafe {
                        dst_p.add(i).write_unaligned(val);
                    }
                }
            }
            4 => {
                let src_a = src.cast::<AtomicU32>();
                let dst_p = dst.cast::<u32>();
                for i in 0..count {
                    // SAFETY: `i < count`, `src_a.add(i)` is 4-byte aligned and in bounds.
                    let val = unsafe { (&*src_a.add(i)).load(Ordering::Relaxed) };
                    // SAFETY: `dst` has `byte_len` writable bytes; unaligned write handles any C alignment.
                    unsafe {
                        dst_p.add(i).write_unaligned(val);
                    }
                }
            }
            2 => {
                let src_a = src.cast::<AtomicU16>();
                let dst_p = dst.cast::<u16>();
                for i in 0..count {
                    // SAFETY: `i < count`, `src_a.add(i)` is 2-byte aligned and in bounds.
                    let val = unsafe { (&*src_a.add(i)).load(Ordering::Relaxed) };
                    // SAFETY: `dst` has `byte_len` writable bytes; unaligned write handles any C alignment.
                    unsafe {
                        dst_p.add(i).write_unaligned(val);
                    }
                }
            }
            _ => {
                let src_a = src.cast::<AtomicU8>();
                for i in 0..count {
                    // SAFETY: `i < count`, `src_a.add(i)` is in bounds.
                    let val = unsafe { (&*src_a.add(i)).load(Ordering::Relaxed) };
                    // SAFETY: `dst` has `byte_len` writable bytes.
                    unsafe {
                        dst.add(i).write(val);
                    }
                }
            }
        }
        Ok(())
    }

    /// Atomically writes `byte_len` bytes from `src` into a flat primitive array starting at
    /// `byte_offset` using element-width `Ordering::Relaxed` hardware atomics.
    ///
    /// When `normalize_boolean` is `true` and this object is a `boolean[]`, non-zero bytes are
    /// normalized to `1` per JNI `SetBooleanArrayRegion`/`ReleaseBooleanArrayElements` semantics.
    ///
    /// # Safety
    /// - `src` must be valid for `byte_len` readable bytes and disjoint from this object's payload.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a primitive array or the byte range is misaligned
    /// or out of bounds.
    pub unsafe fn atomic_write_primitive_bytes(
        &self,
        byte_offset: usize,
        src: *const u8,
        byte_len: usize,
        normalize_boolean: bool,
    ) -> Result<()> {
        let type_id = self.type_id();
        let Some(elem_size) = primitive_array_element_size(type_id) else {
            return Err(InvalidValueType("Expected primitive array".to_owned()));
        };
        let total_bytes = self.array_length().saturating_mul(elem_size);
        let Some(end) = byte_offset.checked_add(byte_len) else {
            return Err(InvalidValueType(
                "primitive array range overflow".to_owned(),
            ));
        };
        if end > total_bytes
            || !byte_offset.is_multiple_of(elem_size)
            || !byte_len.is_multiple_of(elem_size)
        {
            return Err(InvalidValueType(
                "primitive array range out of bounds or misaligned".to_owned(),
            ));
        }
        if byte_len == 0 {
            return Ok(());
        }
        // SAFETY: `byte_offset` and `byte_len` are verified in-bounds multiples of `elem_size`,
        // Immix payloads are 8-byte aligned, and caller guarantees `src` is readable for `byte_len`.
        let dst = unsafe { ObjectHeader::payload_ptr(self.header).add(byte_offset) };
        let count = byte_len / elem_size;
        match elem_size {
            8 => {
                let dst_a = dst.cast::<AtomicU64>();
                let src_p = src.cast::<u64>();
                for i in 0..count {
                    // SAFETY: `src` has `byte_len` readable bytes; unaligned read handles any C alignment.
                    let val = unsafe { src_p.add(i).read_unaligned() };
                    // SAFETY: `i < count`, `dst_a.add(i)` is 8-byte aligned and in bounds.
                    unsafe {
                        (&*dst_a.add(i)).store(val, Ordering::Relaxed);
                    }
                }
            }
            4 => {
                let dst_a = dst.cast::<AtomicU32>();
                let src_p = src.cast::<u32>();
                for i in 0..count {
                    // SAFETY: `src` has `byte_len` readable bytes; unaligned read handles any C alignment.
                    let val = unsafe { src_p.add(i).read_unaligned() };
                    // SAFETY: `i < count`, `dst_a.add(i)` is 4-byte aligned and in bounds.
                    unsafe {
                        (&*dst_a.add(i)).store(val, Ordering::Relaxed);
                    }
                }
            }
            2 => {
                let dst_a = dst.cast::<AtomicU16>();
                let src_p = src.cast::<u16>();
                for i in 0..count {
                    // SAFETY: `src` has `byte_len` readable bytes; unaligned read handles any C alignment.
                    let val = unsafe { src_p.add(i).read_unaligned() };
                    // SAFETY: `i < count`, `dst_a.add(i)` is 2-byte aligned and in bounds.
                    unsafe {
                        (&*dst_a.add(i)).store(val, Ordering::Relaxed);
                    }
                }
            }
            _ => {
                let dst_a = dst.cast::<AtomicU8>();
                let norm = normalize_boolean && type_id == TYPE_ID_BOOLEAN_ARRAY;
                for i in 0..count {
                    // SAFETY: `src` has `byte_len` readable bytes.
                    let raw = unsafe { src.add(i).read() };
                    let val = if norm { u8::from(raw != 0) } else { raw };
                    // SAFETY: `i < count`, `dst_a.add(i)` is in bounds.
                    unsafe {
                        (&*dst_a.add(i)).store(val, Ordering::Relaxed);
                    }
                }
            }
        }
        Ok(())
    }

    /// Performs a lock-free `System.arraycopy` directly on flat Immix array memory.
    ///
    /// # Errors
    /// Returns an error on non-arrays, type mismatch, or out-of-bounds indices.
    pub fn arraycopy_to(
        &self,
        src_pos: usize,
        dst: &Self,
        dst_pos: usize,
        length: usize,
    ) -> Result<()> {
        let src_type = self.type_id();
        let dst_type = dst.type_id();
        let src_len = self.array_length();
        let dst_len = dst.array_length();
        let src_end = src_pos
            .checked_add(length)
            .filter(|&e| e <= src_len)
            .ok_or_else(|| InvalidValueType("source array index out of bounds".to_owned()))?;
        let dst_end = dst_pos
            .checked_add(length)
            .filter(|&e| e <= dst_len)
            .ok_or_else(|| InvalidValueType("destination array index out of bounds".to_owned()))?;
        let _ = (src_end, dst_end);

        if let Some(elem_size) = primitive_array_element_size(src_type) {
            if src_type != dst_type {
                return Err(InvalidValueType(
                    "Array types must match for arraycopy".to_owned(),
                ));
            }
            // SAFETY: bounds and matching primitive element sizes verified above; `self` & `dst` are rooted.
            unsafe {
                flat_arraycopy_prim_raw(
                    self.header,
                    src_pos,
                    dst.header,
                    dst_pos,
                    length,
                    elem_size,
                );
            }
            return Ok(());
        }

        // Reference arrays (`FlatObjectKind::ReferenceArray`).
        let gc = &dst.collector;
        let src_desc = self.collector.types().get(src_type);
        let dst_desc = gc.types().get(dst_type);
        if !matches!(
            (src_desc.map(|d| d.kind), dst_desc.map(|d| d.kind)),
            (
                Some(FlatObjectKind::ReferenceArray),
                Some(FlatObjectKind::ReferenceArray)
            )
        ) {
            return Err(InvalidValueType(
                "source and destination must be arrays".to_owned(),
            ));
        }
        // SAFETY: bounds and reference-array kinds verified above; `self` & `dst` are rooted.
        unsafe {
            flat_arraycopy_ref_raw(gc, self.header, src_pos, dst.header, dst_pos, length);
        }
        Ok(())
    }

    /// Lock-free hardware atomic CAS of `N` bytes at byte offset `start` in a flat primitive array.
    ///
    /// Returns `Ok(None)` if this object is not a primitive array. For naturally aligned 1/2/4/8-byte
    /// accesses fully within the array, uses hardware `AtomicU{8,16,32,64}::compare_exchange`;
    /// unaligned or padded tail accesses fall back to a striped lock.
    ///
    /// # Errors
    /// Returns an error if `start` is outside the primitive array byte bounds.
    #[inline]
    pub fn compare_exchange_bytes<const N: usize>(
        &self,
        start: usize,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Result<Option<[u8; N]>> {
        compare_exchange_bytes_raw(self.header, start, expected, replacement)
    }

    /// Returns the total payload byte length if this object is a flat primitive array, or `None`
    /// for instances and reference arrays.
    #[inline]
    #[must_use]
    pub fn primitive_array_byte_len(&self) -> Option<usize> {
        let elem_size = primitive_array_element_size(self.type_id())?;
        Some(self.array_length().saturating_mul(elem_size))
    }

    /// Atomically reads `N` bytes starting at byte offset `start` of a flat primitive array using
    /// `ordering` (naturally aligned 1/2/4/8-byte accesses use lock-free hardware atomics;
    /// unaligned or short-tail accesses zero-fill trailing bytes and serialize via a striped lock
    /// when `atomic_unaligned` is true).
    ///
    /// Returns `Ok(None)` if this object is not a primitive array.
    ///
    /// # Errors
    /// Returns an error if `start` is outside the primitive array byte bounds.
    #[inline]
    pub fn read_primitive_bytes_ordered<const N: usize>(
        &self,
        start: usize,
        ordering: Ordering,
        atomic_unaligned: bool,
    ) -> Result<Option<[u8; N]>> {
        read_primitive_bytes_ordered_raw(self.header, start, ordering, atomic_unaligned)
    }

    /// Atomically writes `N` bytes starting at byte offset `start` of a flat primitive array using
    /// `ordering` (naturally aligned 1/2/4/8-byte accesses use lock-free hardware atomics;
    /// unaligned accesses serialize via a striped lock when `atomic_unaligned` is true).
    ///
    /// Returns `Ok(None)` if this object is not a primitive array.
    ///
    /// # Errors
    /// Returns an error if `[start, start + N)` exceeds the primitive array byte bounds.
    #[inline]
    pub fn write_primitive_bytes_ordered<const N: usize>(
        &self,
        start: usize,
        bytes: [u8; N],
        ordering: Ordering,
        atomic_unaligned: bool,
    ) -> Result<Option<()>> {
        write_primitive_bytes_ordered_raw(self.header, start, bytes, ordering, atomic_unaligned)
    }

    /// Returns the element count if this object is a primitive or reference array, or `None` for
    /// non-array object instances.
    #[inline]
    #[must_use]
    pub fn array_len(&self) -> Option<usize> {
        let type_id = self.type_id();
        if (TYPE_ID_BOOLEAN_ARRAY..=TYPE_ID_DOUBLE_ARRAY).contains(&type_id) {
            return Some(self.array_length());
        }
        let desc = self.collector.types().get(type_id)?;
        matches!(desc.kind, FlatObjectKind::ReferenceArray).then(|| self.array_length())
    }

    /// Hardware atomic element load for any flat primitive or reference array using `ordering`.
    ///
    /// # Errors
    /// Returns an error if this object is not an array or `index` is out of bounds.
    pub fn array_get_ordered(&self, index: usize, ordering: Ordering) -> Result<Value> {
        let Some(len) = self.array_len() else {
            return Err(InvalidValueType("Expected array".to_owned()));
        };
        if index >= len {
            return Err(InvalidValueType(format!(
                "Array index {index} out of bounds for length {len}"
            )));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        match self.type_id() {
            TYPE_ID_BOOLEAN_ARRAY | TYPE_ID_BYTE_ARRAY => {
                // SAFETY: 1-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI8>().add(index)).load(ordering) };
                Ok(Value::Int(i32::from(v)))
            }
            TYPE_ID_CHAR_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicU16>().add(index)).load(ordering) };
                Ok(Value::Int(i32::from(v)))
            }
            TYPE_ID_SHORT_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI16>().add(index)).load(ordering) };
                Ok(Value::Int(i32::from(v)))
            }
            TYPE_ID_INT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI32>().add(index)).load(ordering) };
                Ok(Value::Int(v))
            }
            TYPE_ID_FLOAT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let bits = unsafe { (&*base.cast::<AtomicI32>().add(index)).load(ordering) };
                Ok(Value::Float(f32::from_bits(bits.cast_unsigned())))
            }
            TYPE_ID_LONG_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI64>().add(index)).load(ordering) };
                Ok(Value::Long(v))
            }
            TYPE_ID_DOUBLE_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let bits = unsafe { (&*base.cast::<AtomicI64>().add(index)).load(ordering) };
                Ok(Value::Double(f64::from_bits(bits.cast_unsigned())))
            }
            _ => {
                let ref_ord = if matches!(ordering, Ordering::SeqCst) {
                    Ordering::SeqCst
                } else {
                    Ordering::Acquire
                };
                // SAFETY: pointer-aligned inside live rooted reference array payload.
                let raw =
                    unsafe { (&*base.cast::<AtomicPtr<ObjectHeader>>().add(index)).load(ref_ord) };
                if raw.is_null() && self.collector.has_foreign_slots() {
                    let byte_offset = HEADER_SIZE + index * size_of::<HeapRef>();
                    if let Some(any) = self.collector.get_foreign_slot(self.header, byte_offset)
                        && let Some(obj) = any.downcast_ref::<Self>()
                    {
                        return Ok(Value::Object(Some(obj.rooted_clone())));
                    }
                }
                Ok(Value::Object(Self::from_heap_ref_rooted(
                    &self.collector,
                    HeapRef::from_header(raw),
                )))
            }
        }
    }

    /// Hardware atomic element store for any flat primitive or reference array using `ordering`.
    ///
    /// # Errors
    /// Returns an error if this object is not an array, `index` is out of bounds, or `value`
    /// has an incompatible type.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Java narrowing conversions for boolean/byte/char/short array elements"
    )]
    pub fn array_set_ordered(&self, index: usize, value: Value, ordering: Ordering) -> Result<()> {
        let Some(len) = self.array_len() else {
            return Err(InvalidValueType("Expected array".to_owned()));
        };
        if index >= len {
            return Err(InvalidValueType(format!(
                "Array index {index} out of bounds for length {len}"
            )));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        match self.type_id() {
            TYPE_ID_BOOLEAN_ARRAY => {
                let b = (value.as_i32()? & 1) as i8;
                // SAFETY: 1-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI8>().add(index)).store(b, ordering);
                }
                Ok(())
            }
            TYPE_ID_BYTE_ARRAY => {
                let b = value.as_i32()? as i8;
                // SAFETY: 1-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI8>().add(index)).store(b, ordering);
                }
                Ok(())
            }
            TYPE_ID_CHAR_ARRAY => {
                let c = value.as_i32()? as u16;
                // SAFETY: 2-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicU16>().add(index)).store(c, ordering);
                }
                Ok(())
            }
            TYPE_ID_SHORT_ARRAY => {
                let s = value.as_i32()? as i16;
                // SAFETY: 2-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI16>().add(index)).store(s, ordering);
                }
                Ok(())
            }
            TYPE_ID_INT_ARRAY => {
                let v = value.as_i32()?;
                // SAFETY: 4-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI32>().add(index)).store(v, ordering);
                }
                Ok(())
            }
            TYPE_ID_FLOAT_ARRAY => {
                let bits = value.as_f32()?.to_bits().cast_signed();
                // SAFETY: 4-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI32>().add(index)).store(bits, ordering);
                }
                Ok(())
            }
            TYPE_ID_LONG_ARRAY => {
                let v = value.as_i64()?;
                // SAFETY: 8-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI64>().add(index)).store(v, ordering);
                }
                Ok(())
            }
            TYPE_ID_DOUBLE_ARRAY => {
                let bits = value.as_f64()?.to_bits().cast_signed();
                // SAFETY: 8-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI64>().add(index)).store(bits, ordering);
                }
                Ok(())
            }
            _ => {
                let Value::Object(opt) = value else {
                    return Err(InvalidValueType(
                        "Reference array element must be an object".to_owned(),
                    ));
                };
                // SAFETY: `index < len` inside live rooted reference array.
                unsafe {
                    write_ref_elem_with_foreign_ordered(
                        &self.collector,
                        self.header,
                        index,
                        opt.as_ref(),
                        ordering,
                    );
                }
                Ok(())
            }
        }
    }

    /// Lock-free hardware atomic CAS on element `index` of any flat primitive or reference array.
    ///
    /// Uses `Ordering::SeqCst` for both success and failure and compares floating-point values
    /// by raw IEEE-754 bit pattern.
    ///
    /// # Errors
    /// Returns an error if this object is not an array, `index` is out of bounds, or
    /// `replacement` has an incompatible type.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines,
        reason = "handles hardware CAS for all 9 JVM flat array element types"
    )]
    pub fn array_compare_exchange(
        &self,
        index: usize,
        expected: &Value,
        replacement: Value,
    ) -> Result<(Value, bool)> {
        let Some(len) = self.array_len() else {
            return Err(InvalidValueType("Expected array".to_owned()));
        };
        if index >= len {
            return Err(InvalidValueType(format!(
                "Array index {index} out of bounds for length {len}"
            )));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        match self.type_id() {
            TYPE_ID_BOOLEAN_ARRAY => {
                // SAFETY: 1-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI8>().add(index) };
                let new_val = (replacement.as_i32()? & 1) as i8;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                if exp_i32 != 0 && exp_i32 != 1 {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                }
                match atom.compare_exchange(
                    exp_i32 as i8,
                    new_val,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_BYTE_ARRAY => {
                // SAFETY: 1-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI8>().add(index) };
                let new_val = replacement.as_i32()? as i8;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = i8::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_CHAR_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicU16>().add(index) };
                let new_val = replacement.as_i32()? as u16;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = u16::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_SHORT_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI16>().add(index) };
                let new_val = replacement.as_i32()? as i16;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = i16::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_INT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI32>().add(index) };
                let new_val = replacement.as_i32()?;
                let Value::Int(exp_val) = *expected else {
                    return Ok((Value::Int(atom.load(Ordering::SeqCst)), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(old), true)),
                    Err(old) => Ok((Value::Int(old), false)),
                }
            }
            TYPE_ID_FLOAT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI32>().add(index) };
                let new_bits = replacement.as_f32()?.to_bits().cast_signed();
                let Value::Float(exp_val) = *expected else {
                    let cur = f32::from_bits(atom.load(Ordering::SeqCst).cast_unsigned());
                    return Ok((Value::Float(cur), false));
                };
                let exp_bits = exp_val.to_bits().cast_signed();
                match atom.compare_exchange(exp_bits, new_bits, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(old) => Ok((Value::Float(f32::from_bits(old.cast_unsigned())), true)),
                    Err(old) => Ok((Value::Float(f32::from_bits(old.cast_unsigned())), false)),
                }
            }
            TYPE_ID_LONG_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI64>().add(index) };
                let new_val = replacement.as_i64()?;
                let Value::Long(exp_val) = *expected else {
                    return Ok((Value::Long(atom.load(Ordering::SeqCst)), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Long(old), true)),
                    Err(old) => Ok((Value::Long(old), false)),
                }
            }
            TYPE_ID_DOUBLE_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI64>().add(index) };
                let new_bits = replacement.as_f64()?.to_bits().cast_signed();
                let Value::Double(exp_val) = *expected else {
                    let cur = f64::from_bits(atom.load(Ordering::SeqCst).cast_unsigned());
                    return Ok((Value::Double(cur), false));
                };
                let exp_bits = exp_val.to_bits().cast_signed();
                match atom.compare_exchange(exp_bits, new_bits, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(old) => Ok((Value::Double(f64::from_bits(old.cast_unsigned())), true)),
                    Err(old) => Ok((Value::Double(f64::from_bits(old.cast_unsigned())), false)),
                }
            }
            _ => match self.as_reference()? {
                FlatReference::Array(array) => array.compare_exchange(index, expected, replacement),
                _ => Err(InvalidValueType("Expected array".to_owned())),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Class;
    use ristretto_classfile::{BaseType, ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_gc::GarbageCollector;

    #[test]
    fn test_atomic_read_write_primitive_bytes_errors_and_zero_len() -> Result<()> {
        let gc = GarbageCollector::new();
        let arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;
        let mut buf = [0u8; 8];

        // Zero-length read and write succeed immediately.
        // SAFETY: zero-length transfer touches no memory.
        unsafe {
            arr.atomic_read_primitive_bytes(0, buf.as_mut_ptr(), 0)?;
        }
        // SAFETY: zero-length transfer touches no memory.
        unsafe {
            arr.atomic_write_primitive_bytes(0, buf.as_ptr(), 0, false)?;
        }

        // Overflowing range fails.
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { arr.atomic_read_primitive_bytes(usize::MAX, buf.as_mut_ptr(), 4) };
        assert!(res.is_err());
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { arr.atomic_write_primitive_bytes(usize::MAX, buf.as_ptr(), 4, false) };
        assert!(res.is_err());

        // Misaligned offset/length and out-of-bounds end fail.
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { arr.atomic_read_primitive_bytes(1, buf.as_mut_ptr(), 4) };
        assert!(res.is_err());
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { arr.atomic_read_primitive_bytes(4, buf.as_mut_ptr(), 8) };
        assert!(res.is_err());
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { arr.atomic_write_primitive_bytes(1, buf.as_ptr(), 4, false) };
        assert!(res.is_err());
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { arr.atomic_write_primitive_bytes(4, buf.as_ptr(), 8, false) };
        assert!(res.is_err());

        // Non-primitive object instance fails.
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("DummyObj")?;
        let class = Class::from(
            None,
            ClassFile {
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class,
                ..Default::default()
            },
        )?;
        let instance = GcObject::try_new_instance(&gc, &class)?;
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { instance.atomic_read_primitive_bytes(0, buf.as_mut_ptr(), 4) };
        assert!(res.is_err());
        // SAFETY: rejected before accessing `buf`.
        let res = unsafe { instance.atomic_write_primitive_bytes(0, buf.as_ptr(), 4, false) };
        assert!(res.is_err());
        Ok(())
    }

    #[test]
    fn test_primitive_bytes_ordered_aligned_unaligned_and_bounds() -> Result<()> {
        let gc = GarbageCollector::new();
        let arr = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 16)?;
        assert_eq!(arr.primitive_array_byte_len(), Some(16));

        for (write_ord, read_ord) in [
            (Ordering::Relaxed, Ordering::Relaxed),
            (Ordering::Release, Ordering::Acquire),
            (Ordering::AcqRel, Ordering::AcqRel),
            (Ordering::SeqCst, Ordering::SeqCst),
        ] {
            // Aligned 1, 2, 4, 8 byte writes and reads.
            arr.write_primitive_bytes_ordered(0, [0x11], write_ord, false)?;
            assert_eq!(
                arr.read_primitive_bytes_ordered::<1>(0, read_ord, false)?,
                Some([0x11])
            );

            arr.write_primitive_bytes_ordered(2, [0x22, 0x33], write_ord, false)?;
            assert_eq!(
                arr.read_primitive_bytes_ordered::<2>(2, read_ord, false)?,
                Some([0x22, 0x33])
            );

            arr.write_primitive_bytes_ordered(4, [0x44, 0x55, 0x66, 0x77], write_ord, false)?;
            assert_eq!(
                arr.read_primitive_bytes_ordered::<4>(4, read_ord, false)?,
                Some([0x44, 0x55, 0x66, 0x77])
            );

            let eight = [1, 2, 3, 4, 5, 6, 7, 8];
            arr.write_primitive_bytes_ordered(8, eight, write_ord, false)?;
            assert_eq!(
                arr.read_primitive_bytes_ordered::<8>(8, read_ord, false)?,
                Some(eight)
            );
        }

        // Unaligned 2/4/8 byte access with both `atomic_unaligned` settings + non-pow2 width 3.
        for atomic_unaligned in [false, true] {
            arr.write_primitive_bytes_ordered(1, [0xA1, 0xA2], Ordering::SeqCst, atomic_unaligned)?;
            assert_eq!(
                arr.read_primitive_bytes_ordered::<2>(1, Ordering::SeqCst, atomic_unaligned)?,
                Some([0xA1, 0xA2])
            );
            arr.write_primitive_bytes_ordered(
                3,
                [0xB1, 0xB2, 0xB3],
                Ordering::Release,
                atomic_unaligned,
            )?;
            assert_eq!(
                arr.read_primitive_bytes_ordered::<3>(3, Ordering::Acquire, atomic_unaligned)?,
                Some([0xB1, 0xB2, 0xB3])
            );
        }

        // Short-tail read zero-fills trailing bytes beyond array end.
        arr.write_primitive_bytes_ordered(14, [0xEE, 0xFF], Ordering::Relaxed, false)?;
        assert_eq!(
            arr.read_primitive_bytes_ordered::<4>(14, Ordering::Relaxed, true)?,
            Some([0xEE, 0xFF, 0, 0])
        );

        // Unaligned CAS exercises striped lock path.
        arr.write_primitive_bytes_ordered(1, [1, 2, 3, 4], Ordering::SeqCst, true)?;
        assert_eq!(
            arr.compare_exchange_bytes(1, [1, 2, 3, 4], [5, 6, 7, 8])?,
            Some([1, 2, 3, 4])
        );
        assert_eq!(
            arr.read_primitive_bytes_ordered::<4>(1, Ordering::SeqCst, true)?,
            Some([5, 6, 7, 8])
        );

        // Bounds errors.
        assert!(
            arr.read_primitive_bytes_ordered::<1>(16, Ordering::Relaxed, false)
                .is_err()
        );
        assert!(
            arr.write_primitive_bytes_ordered(12, [0u8; 8], Ordering::Relaxed, false)
                .is_err()
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises all primitive array width transfers, arraycopy, and CAS edge cases"
    )]
    fn test_array_ops_width_transfers_arraycopy_and_cas_edges() -> Result<()> {
        let gc = GarbageCollector::new();

        // 2-byte, 4-byte, 8-byte atomic_read_primitive_bytes & atomic_write_primitive_bytes.
        for (base_ty, count, width) in [
            (BaseType::Short, 4usize, 2usize),
            (BaseType::Int, 4usize, 4usize),
            (BaseType::Long, 3usize, 8usize),
        ] {
            let arr = GcObject::try_new_primitive_array(&gc, &base_ty, count)?;
            let src_bytes: Vec<u8> = (0..(count * width))
                .map(|i| u8::try_from((i * 7 + 3) & 0xFF).unwrap_or(0))
                .collect();
            let mut dst_bytes = vec![0u8; count * width];
            // SAFETY: `src_bytes` and `dst_bytes` are valid disjoint buffers of `count * width` bytes.
            unsafe {
                arr.atomic_write_primitive_bytes(0, src_bytes.as_ptr(), src_bytes.len(), false)?;
                arr.atomic_read_primitive_bytes(0, dst_bytes.as_mut_ptr(), dst_bytes.len())?;
            }
            assert_eq!(src_bytes, dst_bytes);
        }

        // Aligned 2-byte compare_exchange_bytes_raw (`AtomicU16` path) on short array.
        let s_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Short, 4)?;
        s_arr.write_primitive_bytes_ordered(2, [0x11, 0x22], Ordering::SeqCst, false)?;
        assert_eq!(
            s_arr.compare_exchange_bytes(2, [0x11, 0x22], [0x33, 0x44])?,
            Some([0x11, 0x22])
        );
        assert_eq!(
            s_arr.compare_exchange_bytes(2, [0x11, 0x22], [0x55, 0x66])?,
            Some([0x33, 0x44])
        );

        // Non-primitive-array returns Ok(None) for read/write/cas raw byte operations.
        let mut cp = ConstantPool::new();
        let obj_cls_idx = cp.add_class("SimpleObj")?;
        let obj_cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: cp,
                this_class: obj_cls_idx,
                ..Default::default()
            },
        )?;
        obj_cls.finalize_field_layout()?;
        let inst = GcObject::try_new_instance(&gc, &obj_cls)?;
        assert_eq!(
            inst.read_primitive_bytes_ordered::<4>(0, Ordering::Relaxed, false)?,
            None
        );
        assert!(
            inst.write_primitive_bytes_ordered(0, [1, 2, 3, 4], Ordering::Relaxed, false)?
                .is_none()
        );
        assert_eq!(inst.compare_exchange_bytes(0, [0, 0], [1, 1])?, None);

        // Non-array errors on array_get_ordered, array_set_ordered, array_compare_exchange.
        assert!(inst.array_get_ordered(0, Ordering::Acquire).is_err());
        assert!(
            inst.array_set_ordered(0, Value::Int(0), Ordering::Release)
                .is_err()
        );
        assert!(
            inst.array_compare_exchange(0, &Value::Int(0), Value::Int(1))
                .is_err()
        );

        // arraycopy_to edge cases: length == 0, self same-pos, OOB src/dst, mismatched types, non-arrays.
        let byte_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let int_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 4)?;
        byte_arr.arraycopy_to(0, &byte_arr, 0, 0)?;
        byte_arr.arraycopy_to(1, &byte_arr, 1, 2)?;
        assert!(byte_arr.arraycopy_to(3, &byte_arr, 0, 2).is_err());
        assert!(byte_arr.arraycopy_to(0, &byte_arr, 3, 2).is_err());
        assert!(byte_arr.arraycopy_to(0, &int_arr, 0, 2).is_err());
        assert!(inst.arraycopy_to(0, &inst, 0, 1).is_err());

        // Reference arraycopy zero-length/same-pos + non-object element error + foreign slot read.
        let mut rcp = ConstantPool::new();
        let r_cls_idx = rcp.add_class("[LSimpleObj;")?;
        let r_cls = Class::from(
            None,
            ClassFile {
                constant_pool: rcp,
                this_class: r_cls_idx,
                ..Default::default()
            },
        )?;
        let ref_arr = GcObject::try_new_reference_array(&gc, &r_cls, 3)?;
        ref_arr.arraycopy_to(0, &ref_arr, 0, 0)?;
        ref_arr.arraycopy_to(1, &ref_arr, 1, 1)?;
        assert!(
            ref_arr
                .array_set_ordered(0, Value::Int(5), Ordering::Release)
                .is_err()
        );
        let other_gc = GarbageCollector::new();
        let foreign_obj = GcObject::try_new_instance(&other_gc, &obj_cls)?;
        ref_arr.set_ref_element_at(1, Value::Object(Some(foreign_obj)))?;
        assert!(matches!(
            ref_arr.array_get_ordered(1, Ordering::Acquire)?,
            Value::Object(Some(_))
        ));

        // array_compare_exchange out-of-range expected values for boolean/byte/char/short arrays.
        let bool_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Boolean, 1)?;
        assert!(
            !bool_arr
                .array_compare_exchange(0, &Value::Int(2), Value::Int(1))?
                .1
        );
        assert!(
            !byte_arr
                .array_compare_exchange(0, &Value::Int(200), Value::Int(1))?
                .1
        );
        let char_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Char, 1)?;
        assert!(
            !char_arr
                .array_compare_exchange(0, &Value::Int(-1), Value::Int(65))?
                .1
        );
        assert!(
            !s_arr
                .array_compare_exchange(0, &Value::Int(40_000), Value::Int(1))?
                .1
        );

        // Exercise all atomic byte sizes (1/2/4/8/3 + unaligned + OOB), boolean normalization,
        // and all primitive array_get_ordered / array_set_ordered / array_compare_exchange types.
        let long_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Long, 2)?;
        for ord in [Ordering::Relaxed, Ordering::Release, Ordering::SeqCst] {
            long_arr.write_primitive_bytes_ordered(0, [1u8], ord, false)?;
            long_arr.write_primitive_bytes_ordered(2, [2u8, 3], ord, false)?;
            long_arr.write_primitive_bytes_ordered(4, [4u8, 5, 6, 7], ord, false)?;
            long_arr.write_primitive_bytes_ordered(8, [8u8; 8], ord, false)?;
            long_arr.write_primitive_bytes_ordered(1, [9u8, 10, 11], ord, true)?;
        }
        for ord in [Ordering::Relaxed, Ordering::Acquire, Ordering::SeqCst] {
            assert!(
                long_arr
                    .read_primitive_bytes_ordered::<1>(0, ord, false)?
                    .is_some()
            );
            assert!(
                long_arr
                    .read_primitive_bytes_ordered::<2>(2, ord, false)?
                    .is_some()
            );
            assert!(
                long_arr
                    .read_primitive_bytes_ordered::<4>(4, ord, false)?
                    .is_some()
            );
            assert!(
                long_arr
                    .read_primitive_bytes_ordered::<8>(8, ord, false)?
                    .is_some()
            );
            assert!(
                long_arr
                    .read_primitive_bytes_ordered::<3>(1, ord, true)?
                    .is_some()
            );
        }
        assert!(
            long_arr
                .read_primitive_bytes_ordered::<1>(16, Ordering::Relaxed, false)
                .is_err()
        );
        assert!(
            long_arr
                .write_primitive_bytes_ordered(16, [0u8], Ordering::Relaxed, false)
                .is_err()
        );
        assert!(long_arr.compare_exchange_bytes(16, [0u8], [1u8]).is_err());
        assert!(long_arr.compare_exchange_bytes(0, [1u8], [2u8])?.is_some());
        assert!(
            long_arr
                .compare_exchange_bytes(4, [4u8, 5, 6, 7], [7, 6, 5, 4])?
                .is_some()
        );
        assert!(
            long_arr
                .compare_exchange_bytes(8, [8u8; 8], [1u8; 8])?
                .is_some()
        );
        assert!(
            long_arr
                .compare_exchange_bytes(1, [9u8, 10, 11], [11, 10, 9])?
                .is_some()
        );

        // atomic_read/write error paths + zero-len + normalize_boolean.
        let mut scratch = [0u8; 4];
        // SAFETY: `scratch` is valid and disjoint from heap arrays.
        unsafe {
            assert!(
                inst.atomic_read_primitive_bytes(0, scratch.as_mut_ptr(), 4)
                    .is_err()
            );
            assert!(
                inst.atomic_write_primitive_bytes(0, scratch.as_ptr(), 4, false)
                    .is_err()
            );
            assert!(
                s_arr
                    .atomic_read_primitive_bytes(usize::MAX, scratch.as_mut_ptr(), 2)
                    .is_err()
            );
            assert!(
                s_arr
                    .atomic_write_primitive_bytes(usize::MAX, scratch.as_ptr(), 2, false)
                    .is_err()
            );
            assert!(
                s_arr
                    .atomic_read_primitive_bytes(1, scratch.as_mut_ptr(), 2)
                    .is_err()
            );
            assert!(
                s_arr
                    .atomic_write_primitive_bytes(1, scratch.as_ptr(), 2, false)
                    .is_err()
            );
            s_arr.atomic_read_primitive_bytes(0, scratch.as_mut_ptr(), 0)?;
            s_arr.atomic_write_primitive_bytes(0, scratch.as_ptr(), 0, false)?;
            let raw_bools = [0u8, 42u8];
            let bool2 = GcObject::try_new_primitive_array(&gc, &BaseType::Boolean, 2)?;
            bool2.atomic_write_primitive_bytes(0, raw_bools.as_ptr(), 2, true)?;
            assert_eq!(
                bool2.array_get_ordered(1, Ordering::Acquire)?,
                Value::Int(1)
            );
        }

        // array_get_ordered / array_set_ordered / array_compare_exchange OOB + SeqCst ref load + backward copy.
        assert!(bool_arr.array_get_ordered(5, Ordering::Acquire).is_err());
        assert!(
            bool_arr
                .array_set_ordered(5, Value::Int(1), Ordering::Release)
                .is_err()
        );
        assert!(
            bool_arr
                .array_compare_exchange(5, &Value::Int(0), Value::Int(1))
                .is_err()
        );
        assert!(matches!(
            ref_arr.array_get_ordered(1, Ordering::SeqCst)?,
            Value::Object(Some(_))
        ));
        ref_arr.arraycopy_to(0, &ref_arr, 1, 2)?;
        Ok(())
    }

    #[test]
    fn test_atomic_copy_prim_bytes_relaxed_overlap_and_alignments() {
        // Aligned 128-byte backing buffer to exercise all alignment skews, element sizes, and
        // overlapping forward/backward ranges (matching `Unsafe.copyMemory` semantics).
        #[repr(align(16))]
        struct AlignedBuf([u8; 160]);

        for src_off in 0..16usize {
            for dst_off in 0..16usize {
                for len in [1usize, 2, 4, 7, 8, 15, 16, 24, 31, 32, 48, 63, 64, 95] {
                    let mut actual = AlignedBuf([0u8; 160]);
                    let mut expected = AlignedBuf([0u8; 160]);
                    for (i, b) in actual.0.iter_mut().enumerate() {
                        *b =
                            u8::try_from((i.wrapping_mul(37).wrapping_add(11)) & 0xFF).unwrap_or(0);
                    }
                    expected.0.copy_from_slice(&actual.0);
                    expected.0.copy_within(src_off..src_off + len, dst_off);

                    let src_ptr = actual.0.as_ptr().wrapping_add(src_off);
                    let dst_ptr = actual.0.as_mut_ptr().wrapping_add(dst_off);
                    let src_addr = src_ptr as usize;
                    let dst_addr = dst_ptr as usize;
                    let align_bits = src_addr | dst_addr | len;
                    let elem_size = 1usize << align_bits.trailing_zeros().min(3);
                    let copy_backward =
                        dst_addr > src_addr && dst_addr < src_addr.saturating_add(len);
                    // SAFETY: `src_off + len <= 160` and `dst_off + len <= 160`; alignment and
                    // `copy_backward` satisfy all preconditions of `atomic_copy_prim_bytes_relaxed`.
                    unsafe {
                        atomic_copy_prim_bytes_relaxed(
                            src_ptr,
                            dst_ptr,
                            len,
                            elem_size,
                            copy_backward,
                        );
                    }
                    assert_eq!(
                        actual.0, expected.0,
                        "mismatch for src_off={src_off}, dst_off={dst_off}, len={len}, elem_size={elem_size}, backward={copy_backward}"
                    );
                }
            }
        }
    }
}
