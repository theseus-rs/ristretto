//! Audited bridge for reading and writing both VM-managed native memory and foreign host memory.
//!
//! All VM allocations in [`ristretto_types::NativeMemory`] live at real, pinned host addresses on
//! native targets. Foreign pointers (returned by C `malloc`, static globals, C stack arguments in
//! upcalls, or fallback FFI metadata) live outside [`ristretto_types::NativeMemory`].
//!
//! Every helper classifies the target range atomically against [`ristretto_types::NativeMemory`]
//! first:
//! - Ranges fully contained inside a live managed allocation use the safe managed path.
//! - Ranges that partially overlap a live managed allocation (including trailing page slack) or
//!   overlap a previously freed managed allocation are **always rejected** and never fall through
//!   to raw host pointer dereferencing.
//! - Unmanaged host addresses above the guard page (`0x1_0000`) are permitted only on non-WASM
//!   targets when foreign host access is explicitly enabled on [`ristretto_types::NativeMemory`]
//!   (via `--enable-native-access`, `jdk.module.enable.native.access.*`, or
//!   `ConfigurationBuilder::allow_native_memory_access(true)`).

#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "foreign memory interop dereferences host pointers returned by native code"
    )
)]

use ristretto_types::Error::InternalError;
use ristretto_types::{NativeAccessResult, NativeMemory, Result};
use std::sync::atomic::Ordering;

/// Minimum host address treated as a valid foreign pointer (above the OS null guard page and
/// above small sentinel offsets used by legacy `Unsafe` callers).
const MIN_FOREIGN_HOST_ADDRESS: usize = 0x1_0000;

/// Mutex guarding unaligned atomic compare-and-exchange on foreign host memory.
#[cfg(not(target_family = "wasm"))]
static UNALIGNED_CAS_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn out_of_bounds_error(address: i64, len: usize) -> ristretto_types::Error {
    InternalError(format!(
        "Out-of-bounds native memory access at {address:#x} (len {len})"
    ))
}

fn freed_memory_error(address: i64, len: usize) -> ristretto_types::Error {
    InternalError(format!(
        "Use-after-free native memory access at {address:#x} (len {len})"
    ))
}

fn foreign_access_denied_error(address: i64) -> ristretto_types::Error {
    InternalError(format!(
        "Foreign host native memory access at {address:#x} is disabled; enable via --enable-native-access or ConfigurationBuilder::allow_native_memory_access(true)"
    ))
}

/// Returns `true` when `address` may represent a real foreign host virtual address.
#[must_use]
pub(crate) fn is_foreign_host_address(address: i64) -> bool {
    #[cfg(not(target_family = "wasm"))]
    {
        usize::try_from(address).is_ok_and(|addr| addr >= MIN_FOREIGN_HOST_ADDRESS)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = address;
        false
    }
}

/// Authorizes raw foreign host pointer access for an address already verified to be disjoint
/// from all live and tracked freed [`NativeMemory`] allocations.
fn authorize_foreign_host_address(
    native_mem: &NativeMemory,
    address: i64,
    len: usize,
) -> Result<Option<usize>> {
    let Ok(addr) = usize::try_from(address) else {
        return Ok(None);
    };
    if addr < MIN_FOREIGN_HOST_ADDRESS {
        return Ok(None);
    }
    if addr.checked_add(len).is_none() {
        return Err(out_of_bounds_error(address, len));
    }
    #[cfg(not(target_family = "wasm"))]
    {
        if !native_mem.allows_foreign_host_access()
            && !native_mem.is_registered_foreign_range(addr, len)
        {
            return Err(foreign_access_denied_error(address));
        }
        Ok(Some(addr))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (native_mem, len);
        Err(foreign_access_denied_error(address))
    }
}

#[cfg(not(target_family = "wasm"))]
fn read_foreign_ordered<const N: usize>(addr: usize, ordering: Ordering) -> [u8; N] {
    use portable_atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64};

    let load_ord = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        Ordering::Acquire | Ordering::AcqRel => Ordering::Acquire,
        _ => Ordering::Relaxed,
    };
    let mut out = [0u8; N];
    match N {
        1 => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u8>(addr);
            // SAFETY: `addr` is an authorized foreign pointer; `AtomicU8` has alignment 1.
            let atomic = unsafe { AtomicU8::from_ptr(ptr) };
            out[0] = atomic.load(load_ord);
            out
        }
        2 if addr.is_multiple_of(2) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u16>(addr);
            // SAFETY: `addr` is 2-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU16::from_ptr(ptr) };
            out[..2].copy_from_slice(&atomic.load(load_ord).to_ne_bytes());
            out
        }
        4 if addr.is_multiple_of(4) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u32>(addr);
            // SAFETY: `addr` is 4-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU32::from_ptr(ptr) };
            out[..4].copy_from_slice(&atomic.load(load_ord).to_ne_bytes());
            out
        }
        8 if addr.is_multiple_of(8) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u64>(addr);
            // SAFETY: `addr` is 8-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU64::from_ptr(ptr) };
            out[..8].copy_from_slice(&atomic.load(load_ord).to_ne_bytes());
            out
        }
        _ => {
            let _guard = (load_ord != Ordering::Relaxed).then(|| UNALIGNED_CAS_LOCK.lock());
            let ptr = std::ptr::with_exposed_provenance::<[u8; N]>(addr);
            // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
            let val = unsafe { std::ptr::read_unaligned(ptr) };
            if load_ord != Ordering::Relaxed {
                std::sync::atomic::fence(load_ord);
            }
            val
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn write_foreign_ordered<const N: usize>(addr: usize, bytes: [u8; N], ordering: Ordering) {
    use portable_atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64};

    let store_ord = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        Ordering::Release | Ordering::AcqRel => Ordering::Release,
        _ => Ordering::Relaxed,
    };
    match N {
        1 => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u8>(addr);
            // SAFETY: `addr` is an authorized foreign pointer; `AtomicU8` has alignment 1.
            let atomic = unsafe { AtomicU8::from_ptr(ptr) };
            atomic.store(bytes[0], store_ord);
        }
        2 if addr.is_multiple_of(2) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u16>(addr);
            // SAFETY: `addr` is 2-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU16::from_ptr(ptr) };
            atomic.store(u16::from_ne_bytes([bytes[0], bytes[1]]), store_ord);
        }
        4 if addr.is_multiple_of(4) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u32>(addr);
            // SAFETY: `addr` is 4-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU32::from_ptr(ptr) };
            atomic.store(
                u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                store_ord,
            );
        }
        8 if addr.is_multiple_of(8) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u64>(addr);
            // SAFETY: `addr` is 8-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU64::from_ptr(ptr) };
            atomic.store(
                u64::from_ne_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ]),
                store_ord,
            );
        }
        _ => {
            let _guard = (store_ord != Ordering::Relaxed).then(|| UNALIGNED_CAS_LOCK.lock());
            if store_ord != Ordering::Relaxed {
                std::sync::atomic::fence(store_ord);
            }
            let ptr = std::ptr::with_exposed_provenance_mut::<[u8; N]>(addr);
            // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
            unsafe {
                std::ptr::write_unaligned(ptr, bytes);
            }
            if matches!(store_ord, Ordering::SeqCst) {
                std::sync::atomic::fence(Ordering::SeqCst);
            }
        }
    }
}

#[inline]
fn read_fixed_ordered<const N: usize>(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<[u8; N]>> {
    match native_mem.read_fixed_ordered::<N>(address, ordering) {
        NativeAccessResult::Managed(value) => Ok(Some(value)),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, N)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, N)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, N)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                Ok(Some(read_foreign_ordered::<N>(addr, ordering)))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

#[inline]
fn write_fixed_ordered<const N: usize>(
    native_mem: &NativeMemory,
    address: i64,
    bytes: [u8; N],
    ordering: Ordering,
) -> Result<()> {
    match native_mem.write_fixed_ordered::<N>(address, bytes, ordering) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, N)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, N)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, N)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                write_foreign_ordered::<N>(addr, bytes, ordering);
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Reads an `i8` from VM-managed native memory or an authorized foreign host pointer with
/// `ordering`.
pub(crate) fn read_i8_ordered(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<i8>> {
    Ok(read_fixed_ordered::<1>(native_mem, address, ordering)?.map(i8::from_ne_bytes))
}

/// Reads an `i8` from VM-managed native memory or an authorized foreign host pointer.
pub(crate) fn read_i8(native_mem: &NativeMemory, address: i64) -> Result<Option<i8>> {
    read_i8_ordered(native_mem, address, Ordering::Relaxed)
}

/// Reads an `i16` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn read_i16_ordered(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<i16>> {
    Ok(read_fixed_ordered::<2>(native_mem, address, ordering)?.map(i16::from_ne_bytes))
}

/// Reads an `i16` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_i16(native_mem: &NativeMemory, address: i64) -> Result<Option<i16>> {
    read_i16_ordered(native_mem, address, Ordering::Relaxed)
}

/// Reads an `i32` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn read_i32_ordered(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<i32>> {
    Ok(read_fixed_ordered::<4>(native_mem, address, ordering)?.map(i32::from_ne_bytes))
}

/// Reads an `i32` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_i32(native_mem: &NativeMemory, address: i64) -> Result<Option<i32>> {
    read_i32_ordered(native_mem, address, Ordering::Relaxed)
}

/// Reads an `i64` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn read_i64_ordered(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<i64>> {
    Ok(read_fixed_ordered::<8>(native_mem, address, ordering)?.map(i64::from_ne_bytes))
}

/// Reads an `i64` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_i64(native_mem: &NativeMemory, address: i64) -> Result<Option<i64>> {
    read_i64_ordered(native_mem, address, Ordering::Relaxed)
}

/// Reads an `f32` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn read_f32_ordered(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<f32>> {
    Ok(read_fixed_ordered::<4>(native_mem, address, ordering)?.map(f32::from_ne_bytes))
}

/// Reads an `f32` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_f32(native_mem: &NativeMemory, address: i64) -> Result<Option<f32>> {
    read_f32_ordered(native_mem, address, Ordering::Relaxed)
}

/// Reads an `f64` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn read_f64_ordered(
    native_mem: &NativeMemory,
    address: i64,
    ordering: Ordering,
) -> Result<Option<f64>> {
    Ok(read_fixed_ordered::<8>(native_mem, address, ordering)?.map(f64::from_ne_bytes))
}

/// Reads an `f64` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_f64(native_mem: &NativeMemory, address: i64) -> Result<Option<f64>> {
    read_f64_ordered(native_mem, address, Ordering::Relaxed)
}

/// Writes an `i8` to VM-managed native memory or an authorized foreign host pointer with
/// `ordering`.
pub(crate) fn write_i8_ordered(
    native_mem: &NativeMemory,
    address: i64,
    value: i8,
    ordering: Ordering,
) -> Result<()> {
    write_fixed_ordered(native_mem, address, value.to_ne_bytes(), ordering)
}

/// Writes an `i8` to VM-managed native memory or an authorized foreign host pointer.
pub(crate) fn write_i8(native_mem: &NativeMemory, address: i64, value: i8) -> Result<()> {
    write_i8_ordered(native_mem, address, value, Ordering::Relaxed)
}

/// Writes an `i16` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn write_i16_ordered(
    native_mem: &NativeMemory,
    address: i64,
    value: i16,
    ordering: Ordering,
) -> Result<()> {
    write_fixed_ordered(native_mem, address, value.to_ne_bytes(), ordering)
}

/// Writes an `i16` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_i16(native_mem: &NativeMemory, address: i64, value: i16) -> Result<()> {
    write_i16_ordered(native_mem, address, value, Ordering::Relaxed)
}

/// Writes an `i32` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn write_i32_ordered(
    native_mem: &NativeMemory,
    address: i64,
    value: i32,
    ordering: Ordering,
) -> Result<()> {
    write_fixed_ordered(native_mem, address, value.to_ne_bytes(), ordering)
}

/// Writes an `i32` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_i32(native_mem: &NativeMemory, address: i64, value: i32) -> Result<()> {
    write_i32_ordered(native_mem, address, value, Ordering::Relaxed)
}

/// Writes an `i64` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn write_i64_ordered(
    native_mem: &NativeMemory,
    address: i64,
    value: i64,
    ordering: Ordering,
) -> Result<()> {
    write_fixed_ordered(native_mem, address, value.to_ne_bytes(), ordering)
}

/// Writes an `i64` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_i64(native_mem: &NativeMemory, address: i64, value: i64) -> Result<()> {
    write_i64_ordered(native_mem, address, value, Ordering::Relaxed)
}

/// Writes an `f32` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn write_f32_ordered(
    native_mem: &NativeMemory,
    address: i64,
    value: f32,
    ordering: Ordering,
) -> Result<()> {
    write_fixed_ordered(native_mem, address, value.to_ne_bytes(), ordering)
}

/// Writes an `f32` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_f32(native_mem: &NativeMemory, address: i64, value: f32) -> Result<()> {
    write_f32_ordered(native_mem, address, value, Ordering::Relaxed)
}

/// Writes an `f64` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer with `ordering`.
pub(crate) fn write_f64_ordered(
    native_mem: &NativeMemory,
    address: i64,
    value: f64,
    ordering: Ordering,
) -> Result<()> {
    write_fixed_ordered(native_mem, address, value.to_ne_bytes(), ordering)
}

/// Writes an `f64` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_f64(native_mem: &NativeMemory, address: i64, value: f64) -> Result<()> {
    write_f64_ordered(native_mem, address, value, Ordering::Relaxed)
}

/// Reads `len` bytes from VM-managed native memory or an authorized foreign host pointer.
pub(crate) fn read_bytes(native_mem: &NativeMemory, address: i64, len: usize) -> Result<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    match native_mem.read_bytes_with_status(address, len) {
        NativeAccessResult::Managed(bytes) => Ok(bytes),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, len)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, len)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, len)? else {
                return Ok(native_mem.read_bytes(address, len));
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let mut bytes = Vec::new();
                if bytes.try_reserve_exact(len).is_ok() {
                    bytes.resize(len, 0);
                    let src = std::ptr::with_exposed_provenance::<u8>(addr);
                    // SAFETY: Foreign host access is authorized and `bytes` is a freshly allocated
                    // disjoint buffer of `len` bytes.
                    unsafe {
                        std::ptr::copy_nonoverlapping(src, bytes.as_mut_ptr(), len);
                    }
                }
                Ok(bytes)
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(native_mem.read_bytes(address, len))
            }
        }
    }
}

/// Writes `data` to VM-managed native memory or an authorized foreign host pointer.
pub(crate) fn write_bytes(native_mem: &NativeMemory, address: i64, data: &[u8]) -> Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    match native_mem.write_bytes_with_status(address, data) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, data.len())),
        NativeAccessResult::Freed => Err(freed_memory_error(address, data.len())),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, data.len())?
            else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let dst = std::ptr::with_exposed_provenance_mut::<u8>(addr);
                // SAFETY: Foreign host access is authorized and `data` is disjoint.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Returns `true` when `[address, address + len)` is fully contained in a live managed allocation
/// or is an authorized foreign host memory range.
#[must_use]
pub(crate) fn is_accessible_range(native_mem: &NativeMemory, address: i64, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    match native_mem.classify_range(address, len) {
        NativeAccessResult::Managed(()) => true,
        NativeAccessResult::OutOfBounds | NativeAccessResult::Freed => false,
        NativeAccessResult::Unmanaged => authorize_foreign_host_address(native_mem, address, len)
            .ok()
            .flatten()
            .is_some(),
    }
}

/// Strictly reads `len` bytes from a live managed allocation or an authorized foreign host
/// pointer. Returns `None` for out-of-bounds, freed, low/null, or unauthorized addresses.
pub(crate) fn try_read_bytes(
    native_mem: &NativeMemory,
    address: i64,
    len: usize,
) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    match native_mem.read_bytes_with_status(address, len) {
        NativeAccessResult::Managed(bytes) => Some(bytes),
        NativeAccessResult::OutOfBounds | NativeAccessResult::Freed => None,
        NativeAccessResult::Unmanaged => {
            let addr = authorize_foreign_host_address(native_mem, address, len)
                .ok()
                .flatten()?;
            #[cfg(not(target_family = "wasm"))]
            {
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(len).ok()?;
                bytes.resize(len, 0);
                let src = std::ptr::with_exposed_provenance::<u8>(addr);
                // SAFETY: Foreign host access is authorized and `bytes` is a freshly allocated
                // disjoint buffer of `len` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(src, bytes.as_mut_ptr(), len);
                }
                Some(bytes)
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                None
            }
        }
    }
}

/// Strictly writes `data` to a live managed allocation or an authorized foreign host pointer.
/// Returns `false` for out-of-bounds, freed, low/null, or unauthorized addresses.
#[must_use]
pub(crate) fn try_write_bytes(native_mem: &NativeMemory, address: i64, data: &[u8]) -> bool {
    if data.is_empty() {
        return true;
    }
    match native_mem.write_bytes_with_status(address, data) {
        NativeAccessResult::Managed(()) => true,
        NativeAccessResult::OutOfBounds | NativeAccessResult::Freed => false,
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, data.len())
                .ok()
                .flatten()
            else {
                return false;
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let dst = std::ptr::with_exposed_provenance_mut::<u8>(addr);
                // SAFETY: Foreign host access is authorized and `data` is disjoint.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
                }
                true
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                false
            }
        }
    }
}

/// Fills `len` bytes at `address` with `value` in VM-managed native memory or an authorized
/// foreign host pointer.
pub(crate) fn set_bytes(
    native_mem: &NativeMemory,
    address: i64,
    len: usize,
    value: u8,
) -> Result<()> {
    if len == 0 {
        return Ok(());
    }
    match native_mem.set_bytes_with_status(address, len, value) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, len)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, len)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, len)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let dst = std::ptr::with_exposed_provenance_mut::<u8>(addr);
                // SAFETY: Foreign host access is authorized for the destination pointer and count.
                unsafe {
                    std::ptr::write_bytes(dst, value, len);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn compare_exchange_foreign<const N: usize>(
    addr: usize,
    expected: [u8; N],
    replacement: [u8; N],
) -> [u8; N] {
    use portable_atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};

    match N {
        1 => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u8>(addr);
            // SAFETY: `addr` is an authorized foreign pointer; `AtomicU8` has alignment 1.
            let atomic = unsafe { AtomicU8::from_ptr(ptr) };
            let prev = atomic
                .compare_exchange(
                    expected[0],
                    replacement[0],
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .unwrap_or_else(|v| v);
            let mut out = [0u8; N];
            out[0] = prev;
            out
        }
        2 if addr.is_multiple_of(2) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u16>(addr);
            // SAFETY: `addr` is 2-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU16::from_ptr(ptr) };
            let exp = u16::from_ne_bytes([expected[0], expected[1]]);
            let rep = u16::from_ne_bytes([replacement[0], replacement[1]]);
            let prev = atomic
                .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                .unwrap_or_else(|v| v);
            let mut out = [0u8; N];
            out[..2].copy_from_slice(&prev.to_ne_bytes());
            out
        }
        4 if addr.is_multiple_of(4) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u32>(addr);
            // SAFETY: `addr` is 4-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU32::from_ptr(ptr) };
            let exp = u32::from_ne_bytes([expected[0], expected[1], expected[2], expected[3]]);
            let rep = u32::from_ne_bytes([
                replacement[0],
                replacement[1],
                replacement[2],
                replacement[3],
            ]);
            let prev = atomic
                .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                .unwrap_or_else(|v| v);
            let mut out = [0u8; N];
            out[..4].copy_from_slice(&prev.to_ne_bytes());
            out
        }
        8 if addr.is_multiple_of(8) => {
            let ptr = std::ptr::with_exposed_provenance_mut::<u64>(addr);
            // SAFETY: `addr` is 8-byte aligned and points to authorized foreign memory.
            let atomic = unsafe { AtomicU64::from_ptr(ptr) };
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
            let prev = atomic
                .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                .unwrap_or_else(|v| v);
            let mut out = [0u8; N];
            out[..8].copy_from_slice(&prev.to_ne_bytes());
            out
        }
        _ => {
            let _guard = UNALIGNED_CAS_LOCK.lock();
            let ptr = std::ptr::with_exposed_provenance_mut::<[u8; N]>(addr);
            // SAFETY: Authorized foreign native pointer; unaligned read/write under lock.
            let prev = unsafe { std::ptr::read_unaligned(ptr) };
            if prev == expected {
                // SAFETY: Same valid destination pointer.
                unsafe {
                    std::ptr::write_unaligned(ptr, replacement);
                }
            }
            prev
        }
    }
}

/// Performs an atomic compare-and-exchange of `N` bytes in VM-managed native memory or an
/// authorized foreign host pointer.
pub(crate) fn compare_exchange<const N: usize>(
    native_mem: &NativeMemory,
    address: i64,
    expected: [u8; N],
    replacement: [u8; N],
) -> Result<Option<[u8; N]>> {
    match native_mem.compare_exchange_with_status(address, expected, replacement) {
        NativeAccessResult::Managed(previous) => Ok(Some(previous)),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, N)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, N)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, N)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                Ok(Some(compare_exchange_foreign(addr, expected, replacement)))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn compare_exchange_preserves_adjacent_bytes_and_returns_the_witness() {
        #[repr(align(8))]
        struct AlignedBytes([u8; 32]);

        fn check<const N: usize>(memory: &NativeMemory, address: i64) {
            let first: [u8; N] = std::array::from_fn(|i| u8::try_from(i + 1).expect("byte index"));
            let next = first.map(|b| b + 0x40);
            set_bytes(memory, address - 1, N + 2, 0xAB).expect("set sentinel bytes");
            write_bytes(memory, address, &first).expect("write initial bytes");
            assert_eq!(
                compare_exchange(memory, address, next, first).expect("cas miss"),
                Some(first)
            );
            assert_eq!(
                compare_exchange(memory, address, first, next).expect("cas hit"),
                Some(first)
            );
            assert_eq!(read_bytes(memory, address, N).expect("read swapped"), next);
            assert_eq!(
                read_bytes(memory, address - 1, 1).expect("read leading guard"),
                [0xAB]
            );
            assert_eq!(
                read_bytes(memory, address + i64::try_from(N).expect("width"), 1)
                    .expect("read trailing guard"),
                [0xAB]
            );
        }

        let memory = NativeMemory::with_foreign_host_access(true);
        let mut foreign = AlignedBytes([0; 32]);
        let foreign_base =
            i64::try_from(foreign.0.as_mut_ptr().expose_provenance()).expect("host address");
        let managed_base = memory.allocate(32).expect("managed allocation");
        for base in [foreign_base, managed_base] {
            for offset in [8, 9] {
                let address = base + offset;
                check::<1>(&memory, address);
                check::<2>(&memory, address);
                check::<4>(&memory, address);
                check::<8>(&memory, address);
            }
        }
    }

    #[test]
    fn test_foreign_host_read_write_and_cas_when_enabled() {
        let native_mem = NativeMemory::with_foreign_host_access(true);
        let mut backing = Box::new([0u64; 4]);
        let addr = i64::try_from(backing.as_mut_ptr().expose_provenance()).expect("host address");
        assert!(is_foreign_host_address(addr));
        assert!(!is_foreign_host_address(0));
        assert!(!is_foreign_host_address(42));

        write_i32(&native_mem, addr, 0x1234_5678).expect("write_i32");
        assert_eq!(
            read_i32(&native_mem, addr).expect("read_i32"),
            Some(0x1234_5678)
        );

        write_f64(&native_mem, addr + 8, std::f64::consts::PI).expect("write_f64");
        assert_eq!(
            read_f64(&native_mem, addr + 8).expect("read_f64"),
            Some(std::f64::consts::PI)
        );

        let prev = compare_exchange(
            &native_mem,
            addr,
            0x1234_5678i32.to_ne_bytes(),
            0x0BAD_F00Di32.to_ne_bytes(),
        )
        .expect("compare_exchange");
        assert_eq!(prev, Some(0x1234_5678i32.to_ne_bytes()));
        assert_eq!(
            read_i32(&native_mem, addr).expect("read_i32"),
            Some(0x0BAD_F00D)
        );

        set_bytes(&native_mem, addr + 16, 8, 0xAA).expect("set_bytes");
        assert_eq!(
            read_bytes(&native_mem, addr + 16, 8).expect("read_bytes"),
            vec![0xAA; 8]
        );
    }

    #[test]
    fn test_foreign_host_access_blocked_by_default() {
        let native_mem = NativeMemory::new();
        let mut backing = Box::new([0x1122_3344_5566_7788u64; 2]);
        let addr = i64::try_from(backing.as_mut_ptr().expose_provenance()).expect("host address");

        assert!(read_i8(&native_mem, addr).is_err());
        assert!(read_i16(&native_mem, addr).is_err());
        assert!(read_i32(&native_mem, addr).is_err());
        assert!(read_i64(&native_mem, addr).is_err());
        assert!(read_f32(&native_mem, addr).is_err());
        assert!(read_f64(&native_mem, addr).is_err());
        assert!(read_bytes(&native_mem, addr, 4).is_err());
        assert!(write_i8(&native_mem, addr, 1).is_err());
        assert!(write_i16(&native_mem, addr, 1).is_err());
        assert!(write_i32(&native_mem, addr, 1).is_err());
        assert!(write_i64(&native_mem, addr, 1).is_err());
        assert!(write_f32(&native_mem, addr, 1.0).is_err());
        assert!(write_f64(&native_mem, addr, 1.0).is_err());
        assert!(write_bytes(&native_mem, addr, &[1, 2, 3, 4]).is_err());
        assert!(set_bytes(&native_mem, addr, 4, 0xFF).is_err());
        assert!(compare_exchange(&native_mem, addr, [0; 4], [1; 4]).is_err());
        // Host memory remained completely untouched.
        assert_eq!(backing.first().copied(), Some(0x1122_3344_5566_7788u64));
    }

    #[test]
    fn test_freed_and_partially_oob_managed_memory_never_falls_through() {
        // Even with foreign host access enabled, freed and partially-OOB NativeMemory ranges
        // MUST be rejected instead of falling through to raw unsafe pointer dereferencing.
        let native_mem = NativeMemory::with_foreign_host_access(true);
        let addr = native_mem.allocate(8).expect("allocate 8 bytes");
        write_i64(&native_mem, addr, 0x0102_0304_0506_0708).expect("in-bounds write");
        assert_eq!(
            read_i64(&native_mem, addr).expect("in-bounds read"),
            Some(0x0102_0304_0506_0708)
        );

        // Partially OOB (starts inside logical range, overflows past end).
        assert!(read_i64(&native_mem, addr + 4).is_err());
        assert!(write_i64(&native_mem, addr + 4, 0).is_err());
        assert!(read_bytes(&native_mem, addr + 4, 8).is_err());
        assert!(write_bytes(&native_mem, addr + 4, &[0; 8]).is_err());
        assert!(set_bytes(&native_mem, addr + 4, 8, 0xCC).is_err());
        assert!(compare_exchange(&native_mem, addr + 4, [0; 8], [1; 8]).is_err());

        // Past logical end within the allocation's 4 KiB page slack.
        assert!(read_i32(&native_mem, addr + 16).is_err());
        assert!(write_i32(&native_mem, addr + 16, 1).is_err());

        // Starts before allocation and spills into it.
        assert!(read_i64(&native_mem, addr - 4).is_err());
        assert!(write_i64(&native_mem, addr - 4, 1).is_err());

        // Free and verify every operation rejects the freed address.
        native_mem.free(addr);
        assert!(read_i8(&native_mem, addr).is_err());
        assert!(read_i32(&native_mem, addr).is_err());
        assert!(read_i64(&native_mem, addr).is_err());
        assert!(read_bytes(&native_mem, addr, 4).is_err());
        assert!(write_i8(&native_mem, addr, 1).is_err());
        assert!(write_i32(&native_mem, addr, 1).is_err());
        assert!(write_i64(&native_mem, addr, 1).is_err());
        assert!(write_bytes(&native_mem, addr, &[1, 2, 3, 4]).is_err());
        assert!(set_bytes(&native_mem, addr, 4, 0xFF).is_err());
        assert!(compare_exchange(&native_mem, addr, [0; 4], [1; 4]).is_err());
    }

    #[test]
    fn test_ordered_read_write_all_widths_alignments_and_sentinel() {
        #[repr(align(8))]
        struct Aligned([u8; 64]);

        let memory = NativeMemory::with_foreign_host_access(true);
        let mut foreign = Aligned([0; 64]);
        let foreign_base =
            i64::try_from(foreign.0.as_mut_ptr().expose_provenance()).expect("host address");
        let managed_base = memory.allocate(64).expect("managed allocation");

        for base in [foreign_base, managed_base] {
            for offset in [8i64, 9i64] {
                let addr = base + offset;
                for (w_ord, r_ord) in [
                    (Ordering::Relaxed, Ordering::Relaxed),
                    (Ordering::Release, Ordering::Acquire),
                    (Ordering::AcqRel, Ordering::AcqRel),
                    (Ordering::SeqCst, Ordering::SeqCst),
                ] {
                    write_i8_ordered(&memory, addr, -42, w_ord).expect("write_i8_ordered");
                    assert_eq!(
                        read_i8_ordered(&memory, addr, r_ord).expect("read_i8_ordered"),
                        Some(-42)
                    );

                    write_i16_ordered(&memory, addr, -1234, w_ord).expect("write_i16_ordered");
                    assert_eq!(
                        read_i16_ordered(&memory, addr, r_ord).expect("read_i16_ordered"),
                        Some(-1234)
                    );

                    write_i32_ordered(&memory, addr, 0x1234_5678, w_ord)
                        .expect("write_i32_ordered");
                    assert_eq!(
                        read_i32_ordered(&memory, addr, r_ord).expect("read_i32_ordered"),
                        Some(0x1234_5678)
                    );

                    write_i64_ordered(&memory, addr, 0x0102_0304_0506_0708, w_ord)
                        .expect("write_i64_ordered");
                    assert_eq!(
                        read_i64_ordered(&memory, addr, r_ord).expect("read_i64_ordered"),
                        Some(0x0102_0304_0506_0708)
                    );

                    write_f32_ordered(&memory, addr, 3.25, w_ord).expect("write_f32_ordered");
                    assert_eq!(
                        read_f32_ordered(&memory, addr, r_ord)
                            .expect("read_f32_ordered")
                            .map(f32::to_bits),
                        Some(3.25f32.to_bits())
                    );

                    write_f64_ordered(&memory, addr, -6.5, w_ord).expect("write_f64_ordered");
                    assert_eq!(
                        read_f64_ordered(&memory, addr, r_ord)
                            .expect("read_f64_ordered")
                            .map(f64::to_bits),
                        Some((-6.5f64).to_bits())
                    );
                }

                // Exercise non-ordered convenience wrappers too.
                write_i8(&memory, addr, 17).expect("write_i8");
                assert_eq!(read_i8(&memory, addr).expect("read_i8"), Some(17));
                write_i16(&memory, addr, 321).expect("write_i16");
                assert_eq!(read_i16(&memory, addr).expect("read_i16"), Some(321));
                write_f32(&memory, addr, 1.5).expect("write_f32");
                assert_eq!(
                    read_f32(&memory, addr).expect("read_f32").map(f32::to_bits),
                    Some(1.5f32.to_bits())
                );
            }
        }

        // Small sentinel addresses (< FOREIGN_HOST_MIN_ADDRESS) are no-ops / None.
        assert_eq!(
            read_i8_ordered(&memory, 16, Ordering::SeqCst).expect("sentinel read_i8"),
            None
        );
        write_i8_ordered(&memory, 16, 1, Ordering::SeqCst).expect("sentinel write_i8");
        assert_eq!(
            read_i64_ordered(&memory, 16, Ordering::SeqCst).expect("sentinel read_i64"),
            None
        );
        write_i64_ordered(&memory, 16, 1, Ordering::SeqCst).expect("sentinel write_i64");
    }

    #[test]
    fn test_strict_helpers_managed_and_foreign() {
        let memory = NativeMemory::new();
        let managed = memory.allocate(8).expect("managed");
        assert!(is_accessible_range(&memory, managed, 8));
        assert!(!is_accessible_range(&memory, managed, 9));
        assert!(try_write_bytes(&memory, managed, b"12345678"));
        assert_eq!(
            try_read_bytes(&memory, managed, 8),
            Some(b"12345678".to_vec())
        );
        assert_eq!(try_read_bytes(&memory, managed, 9), None);
        assert!(!try_write_bytes(&memory, managed, b"123456789"));

        // Freed managed range must be rejected even if global foreign access is enabled later.
        memory.free(managed);
        memory.set_allow_foreign_host_access(true);
        assert!(!is_accessible_range(&memory, managed, 8));
        assert_eq!(try_read_bytes(&memory, managed, 8), None);
        assert!(!try_write_bytes(&memory, managed, b"12345678"));

        // Low/null and negative addresses are always rejected by strict helpers.
        assert!(!is_accessible_range(&memory, 0, 4));
        assert!(!is_accessible_range(&memory, 16, 4));
        assert!(!is_accessible_range(&memory, -16, 4));
        assert_eq!(try_read_bytes(&memory, 0, 4), None);
        assert!(!try_write_bytes(&memory, 16, b"abcd"));

        // Foreign host buffer requires either registered range or global foreign access.
        let mut foreign = *b"\x89PNG\r\n\x1a\n";
        let foreign_usize = foreign.as_mut_ptr().expose_provenance();
        let foreign_addr = i64::try_from(foreign_usize).expect("host address");

        let restricted = NativeMemory::new();
        assert!(!is_accessible_range(
            &restricted,
            foreign_addr,
            foreign.len()
        ));
        assert_eq!(
            try_read_bytes(&restricted, foreign_addr, foreign.len()),
            None
        );
        assert!(!try_write_bytes(&restricted, foreign_addr, b"xxxxxxxx"));

        restricted.register_foreign_range(foreign_usize, foreign.len());
        assert!(is_accessible_range(
            &restricted,
            foreign_addr,
            foreign.len()
        ));
        assert!(!is_accessible_range(
            &restricted,
            foreign_addr,
            foreign.len() + 1
        ));
        assert_eq!(
            try_read_bytes(&restricted, foreign_addr, foreign.len()),
            Some(b"\x89PNG\r\n\x1a\n".to_vec())
        );

        assert!(is_accessible_range(&memory, foreign_addr, foreign.len()));
        assert!(try_write_bytes(&memory, foreign_addr, b"ABCDEFGH"));
        assert_eq!(&foreign, b"ABCDEFGH");
    }

    #[test]
    fn test_zero_len_negative_sentinel_registered_and_reserve_failure() {
        let memory = NativeMemory::with_foreign_host_access(true);
        let mut backing = Box::new([0x5Au8; 16]);
        let foreign_addr =
            i64::try_from(backing.as_mut_ptr().expose_provenance()).expect("host address");

        // Zero-length read/write/set are immediate no-ops.
        assert_eq!(
            read_bytes(&memory, foreign_addr, 0).expect("len 0"),
            Vec::<u8>::new()
        );
        write_bytes(&memory, foreign_addr, &[]).expect("empty write");
        set_bytes(&memory, foreign_addr, 0, 0xFF).expect("zero set");

        // Negative addresses return Ok(None) / no-op instead of erroring.
        assert_eq!(read_i8(&memory, -1).expect("neg read"), None);
        write_i8(&memory, -1, 1).expect("neg write");
        assert_eq!(
            compare_exchange(&memory, -1, [0], [1]).expect("neg cas"),
            None
        );

        // Small sentinel addresses (< MIN_FOREIGN_HOST_ADDRESS) fall back cleanly.
        assert_eq!(
            read_bytes(&memory, 16, 4).expect("sentinel read_bytes"),
            vec![0u8; 4]
        );
        write_bytes(&memory, 16, &[1, 2, 3, 4]).expect("sentinel write_bytes");
        set_bytes(&memory, 16, 4, 0xCC).expect("sentinel set_bytes");
        assert_eq!(
            compare_exchange(&memory, 16, [0; 4], [1; 4]).expect("sentinel cas"),
            None
        );

        // Overflowing read_bytes len is rejected by `addr.checked_add(len)`.
        assert!(read_bytes(&memory, foreign_addr, usize::MAX).is_err());

        // Huge non-overflowing read_bytes len triggers try_reserve_exact failure safely without dereferencing.
        let reserve_fail_len = 1usize << (usize::BITS - 1);
        if usize::try_from(foreign_addr)
            .ok()
            .and_then(|addr| addr.checked_add(reserve_fail_len))
            .is_some()
        {
            assert_eq!(
                read_bytes(&memory, foreign_addr, reserve_fail_len).expect("reserve fail"),
                [] as [u8; 0]
            );
        }

        // Registered foreign range permits access even when global foreign host access is disabled.
        let restricted = NativeMemory::new();
        let addr_usize = usize::try_from(foreign_addr).expect("addr usize");
        restricted.register_foreign_range(addr_usize, 16);
        assert_eq!(
            read_i8(&restricted, foreign_addr).expect("registered read"),
            Some(0x5A)
        );
        write_i8(&restricted, foreign_addr, 0x33).expect("registered write");
        assert_eq!(
            read_i8(&restricted, foreign_addr).expect("registered verify"),
            Some(0x33)
        );

        // Non-power-of-two width CAS exercises the fallback locked branch.
        assert_eq!(
            compare_exchange(&memory, foreign_addr + 1, [0x5A; 3], [0x77; 3]).expect("cas 3"),
            Some([0x5A; 3])
        );
        assert_eq!(
            read_bytes(&memory, foreign_addr + 1, 3).expect("read 3"),
            vec![0x77; 3]
        );
    }
}
