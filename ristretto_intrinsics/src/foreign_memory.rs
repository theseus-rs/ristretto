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

/// Reads an `i8` from VM-managed native memory or an authorized foreign host pointer.
pub(crate) fn read_i8(native_mem: &NativeMemory, address: i64) -> Result<Option<i8>> {
    match native_mem.read_with_status(address, 1, |bytes| {
        bytes.first().copied().map(u8::cast_signed)
    }) {
        NativeAccessResult::Managed(value) => Ok(value),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 1)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 1)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 1)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance::<i8>(addr);
                // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
                Ok(Some(unsafe { std::ptr::read_unaligned(ptr) }))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

/// Reads an `i16` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_i16(native_mem: &NativeMemory, address: i64) -> Result<Option<i16>> {
    match native_mem.read_with_status(address, 2, |bytes| {
        <[u8; 2]>::try_from(bytes).map(i16::from_ne_bytes).ok()
    }) {
        NativeAccessResult::Managed(value) => Ok(value),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 2)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 2)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 2)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance::<i16>(addr);
                // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
                Ok(Some(unsafe { std::ptr::read_unaligned(ptr) }))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

/// Reads an `i32` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_i32(native_mem: &NativeMemory, address: i64) -> Result<Option<i32>> {
    match native_mem.read_with_status(address, 4, |bytes| {
        <[u8; 4]>::try_from(bytes).map(i32::from_ne_bytes).ok()
    }) {
        NativeAccessResult::Managed(value) => Ok(value),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 4)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 4)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 4)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance::<i32>(addr);
                // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
                Ok(Some(unsafe { std::ptr::read_unaligned(ptr) }))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

/// Reads an `i64` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_i64(native_mem: &NativeMemory, address: i64) -> Result<Option<i64>> {
    match native_mem.read_with_status(address, 8, |bytes| {
        <[u8; 8]>::try_from(bytes).map(i64::from_ne_bytes).ok()
    }) {
        NativeAccessResult::Managed(value) => Ok(value),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 8)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 8)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 8)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance::<i64>(addr);
                // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
                Ok(Some(unsafe { std::ptr::read_unaligned(ptr) }))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

/// Reads an `f32` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_f32(native_mem: &NativeMemory, address: i64) -> Result<Option<f32>> {
    match native_mem.read_with_status(address, 4, |bytes| {
        <[u8; 4]>::try_from(bytes).map(f32::from_ne_bytes).ok()
    }) {
        NativeAccessResult::Managed(value) => Ok(value),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 4)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 4)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 4)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance::<f32>(addr);
                // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
                Ok(Some(unsafe { std::ptr::read_unaligned(ptr) }))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

/// Reads an `f64` (native endian) from VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn read_f64(native_mem: &NativeMemory, address: i64) -> Result<Option<f64>> {
    match native_mem.read_with_status(address, 8, |bytes| {
        <[u8; 8]>::try_from(bytes).map(f64::from_ne_bytes).ok()
    }) {
        NativeAccessResult::Managed(value) => Ok(value),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 8)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 8)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 8)? else {
                return Ok(None);
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance::<f64>(addr);
                // SAFETY: Foreign host access is authorized and unaligned read avoids UB.
                Ok(Some(unsafe { std::ptr::read_unaligned(ptr) }))
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = addr;
                Ok(None)
            }
        }
    }
}

/// Writes an `i8` to VM-managed native memory or an authorized foreign host pointer.
pub(crate) fn write_i8(native_mem: &NativeMemory, address: i64, value: i8) -> Result<()> {
    match native_mem.write_bytes_with_status(address, &[value.cast_unsigned()]) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 1)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 1)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 1)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance_mut::<i8>(addr);
                // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
                unsafe {
                    std::ptr::write_unaligned(ptr, value);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Writes an `i16` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_i16(native_mem: &NativeMemory, address: i64, value: i16) -> Result<()> {
    match native_mem.write_bytes_with_status(address, &value.to_ne_bytes()) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 2)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 2)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 2)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance_mut::<i16>(addr);
                // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
                unsafe {
                    std::ptr::write_unaligned(ptr, value);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Writes an `i32` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_i32(native_mem: &NativeMemory, address: i64, value: i32) -> Result<()> {
    match native_mem.write_bytes_with_status(address, &value.to_ne_bytes()) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 4)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 4)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 4)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance_mut::<i32>(addr);
                // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
                unsafe {
                    std::ptr::write_unaligned(ptr, value);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Writes an `i64` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_i64(native_mem: &NativeMemory, address: i64, value: i64) -> Result<()> {
    match native_mem.write_bytes_with_status(address, &value.to_ne_bytes()) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 8)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 8)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 8)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance_mut::<i64>(addr);
                // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
                unsafe {
                    std::ptr::write_unaligned(ptr, value);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Writes an `f32` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_f32(native_mem: &NativeMemory, address: i64, value: f32) -> Result<()> {
    match native_mem.write_bytes_with_status(address, &value.to_ne_bytes()) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 4)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 4)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 4)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance_mut::<f32>(addr);
                // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
                unsafe {
                    std::ptr::write_unaligned(ptr, value);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
}

/// Writes an `f64` (native endian) to VM-managed native memory or an authorized foreign host
/// pointer.
pub(crate) fn write_f64(native_mem: &NativeMemory, address: i64, value: f64) -> Result<()> {
    match native_mem.write_bytes_with_status(address, &value.to_ne_bytes()) {
        NativeAccessResult::Managed(()) => Ok(()),
        NativeAccessResult::OutOfBounds => Err(out_of_bounds_error(address, 8)),
        NativeAccessResult::Freed => Err(freed_memory_error(address, 8)),
        NativeAccessResult::Unmanaged => {
            let Some(addr) = authorize_foreign_host_address(native_mem, address, 8)? else {
                return Ok(());
            };
            #[cfg(not(target_family = "wasm"))]
            {
                let ptr = std::ptr::with_exposed_provenance_mut::<f64>(addr);
                // SAFETY: Foreign host access is authorized and unaligned write avoids UB.
                unsafe {
                    std::ptr::write_unaligned(ptr, value);
                }
            }
            #[cfg(target_family = "wasm")]
            let _ = addr;
            Ok(())
        }
    }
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
}
