//! Audited bridge for reading and writing both VM-managed native memory and foreign host memory.
//!
//! All VM allocations in [`ristretto_types::NativeMemory`] live at real, pinned host addresses on
//! native targets. Foreign pointers (returned by C `malloc`, static globals, C stack arguments in
//! upcalls, or fallback FFI metadata) live outside [`ristretto_types::NativeMemory`]. Every helper
//! checks `NativeMemory` first and only touches raw host memory on non-WebAssembly targets for
//! non-null addresses above the guard page (`0x1_0000`).

#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "foreign memory interop dereferences host pointers returned by native code"
    )
)]

use ristretto_types::NativeMemory;

/// Minimum host address treated as a valid foreign pointer (above the OS null guard page and
/// above small sentinel offsets used by legacy `Unsafe` callers).
#[cfg(not(target_family = "wasm"))]
const MIN_FOREIGN_HOST_ADDRESS: usize = 0x1_0000;

/// Mutex guarding unaligned atomic compare-and-exchange on foreign host memory.
#[cfg(not(target_family = "wasm"))]
static UNALIGNED_CAS_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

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

/// Reads an `i8` from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_i8(native_mem: &NativeMemory, address: i64) -> Option<i8> {
    if let Some(value) = native_mem.read_i8(address) {
        return Some(value);
    }
    #[cfg(not(target_family = "wasm"))]
    if is_foreign_host_address(address) {
        let ptr = std::ptr::with_exposed_provenance::<i8>(usize::try_from(address).ok()?);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned read avoids UB.
        return Some(unsafe { std::ptr::read_unaligned(ptr) });
    }
    None
}

/// Reads an `i16` (native endian) from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_i16(native_mem: &NativeMemory, address: i64) -> Option<i16> {
    if let Some(value) = native_mem.read_i16(address) {
        return Some(value);
    }
    #[cfg(not(target_family = "wasm"))]
    if is_foreign_host_address(address) {
        let ptr = std::ptr::with_exposed_provenance::<i16>(usize::try_from(address).ok()?);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned read avoids UB.
        return Some(unsafe { std::ptr::read_unaligned(ptr) });
    }
    None
}

/// Reads an `i32` (native endian) from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_i32(native_mem: &NativeMemory, address: i64) -> Option<i32> {
    if let Some(value) = native_mem.read_i32(address) {
        return Some(value);
    }
    #[cfg(not(target_family = "wasm"))]
    if is_foreign_host_address(address) {
        let ptr = std::ptr::with_exposed_provenance::<i32>(usize::try_from(address).ok()?);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned read avoids UB.
        return Some(unsafe { std::ptr::read_unaligned(ptr) });
    }
    None
}

/// Reads an `i64` (native endian) from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_i64(native_mem: &NativeMemory, address: i64) -> Option<i64> {
    if let Some(value) = native_mem.read_i64(address) {
        return Some(value);
    }
    #[cfg(not(target_family = "wasm"))]
    if is_foreign_host_address(address) {
        let ptr = std::ptr::with_exposed_provenance::<i64>(usize::try_from(address).ok()?);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned read avoids UB.
        return Some(unsafe { std::ptr::read_unaligned(ptr) });
    }
    None
}

/// Reads an `f32` (native endian) from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_f32(native_mem: &NativeMemory, address: i64) -> Option<f32> {
    if let Some(value) = native_mem.read_f32(address) {
        return Some(value);
    }
    #[cfg(not(target_family = "wasm"))]
    if is_foreign_host_address(address) {
        let ptr = std::ptr::with_exposed_provenance::<f32>(usize::try_from(address).ok()?);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned read avoids UB.
        return Some(unsafe { std::ptr::read_unaligned(ptr) });
    }
    None
}

/// Reads an `f64` (native endian) from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_f64(native_mem: &NativeMemory, address: i64) -> Option<f64> {
    if let Some(value) = native_mem.read_f64(address) {
        return Some(value);
    }
    #[cfg(not(target_family = "wasm"))]
    if is_foreign_host_address(address) {
        let ptr = std::ptr::with_exposed_provenance::<f64>(usize::try_from(address).ok()?);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned read avoids UB.
        return Some(unsafe { std::ptr::read_unaligned(ptr) });
    }
    None
}

/// Writes an `i8` to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_i8(native_mem: &NativeMemory, address: i64, value: i8) {
    if native_mem.try_write_bytes(address, &[value.cast_unsigned()]) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let ptr = std::ptr::with_exposed_provenance_mut::<i8>(addr);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned write avoids UB.
        unsafe {
            std::ptr::write_unaligned(ptr, value);
        }
    }
}

/// Writes an `i16` (native endian) to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_i16(native_mem: &NativeMemory, address: i64, value: i16) {
    if native_mem.try_write_bytes(address, &value.to_ne_bytes()) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let ptr = std::ptr::with_exposed_provenance_mut::<i16>(addr);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned write avoids UB.
        unsafe {
            std::ptr::write_unaligned(ptr, value);
        }
    }
}

/// Writes an `i32` (native endian) to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_i32(native_mem: &NativeMemory, address: i64, value: i32) {
    if native_mem.try_write_bytes(address, &value.to_ne_bytes()) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let ptr = std::ptr::with_exposed_provenance_mut::<i32>(addr);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned write avoids UB.
        unsafe {
            std::ptr::write_unaligned(ptr, value);
        }
    }
}

/// Writes an `i64` (native endian) to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_i64(native_mem: &NativeMemory, address: i64, value: i64) {
    if native_mem.try_write_bytes(address, &value.to_ne_bytes()) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let ptr = std::ptr::with_exposed_provenance_mut::<i64>(addr);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned write avoids UB.
        unsafe {
            std::ptr::write_unaligned(ptr, value);
        }
    }
}

/// Writes an `f32` (native endian) to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_f32(native_mem: &NativeMemory, address: i64, value: f32) {
    if native_mem.try_write_bytes(address, &value.to_ne_bytes()) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let ptr = std::ptr::with_exposed_provenance_mut::<f32>(addr);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned write avoids UB.
        unsafe {
            std::ptr::write_unaligned(ptr, value);
        }
    }
}

/// Writes an `f64` (native endian) to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_f64(native_mem: &NativeMemory, address: i64, value: f64) {
    if native_mem.try_write_bytes(address, &value.to_ne_bytes()) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let ptr = std::ptr::with_exposed_provenance_mut::<f64>(addr);
        // SAFETY: Caller supplied a foreign native pointer via Unsafe/FFM; unaligned write avoids UB.
        unsafe {
            std::ptr::write_unaligned(ptr, value);
        }
    }
}

/// Reads `len` bytes from VM-managed native memory or a foreign host pointer.
#[must_use]
pub(crate) fn read_bytes(native_mem: &NativeMemory, address: i64, len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    if let Some(bytes) = native_mem.try_read_bytes(address, len) {
        return bytes;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let mut bytes = Vec::new();
        if bytes.try_reserve_exact(len).is_ok() {
            bytes.resize(len, 0);
            let src = std::ptr::with_exposed_provenance::<u8>(addr);
            // SAFETY: Caller supplied a foreign native pointer and length via Unsafe/FFM;
            // `bytes` is a freshly allocated disjoint buffer of `len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(src, bytes.as_mut_ptr(), len);
            }
        }
        return bytes;
    }
    native_mem.read_bytes(address, len)
}

/// Writes `data` to VM-managed native memory or a foreign host pointer.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn write_bytes(native_mem: &NativeMemory, address: i64, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    if native_mem.try_write_bytes(address, data) {
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let dst = std::ptr::with_exposed_provenance_mut::<u8>(addr);
        // SAFETY: Caller supplied a foreign native destination pointer and `data` is disjoint.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
        }
    }
}

/// Fills `len` bytes at `address` with `value` in VM-managed native memory or foreign host memory.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::needless_return,
        reason = "non-wasm targets fall through to foreign host pointer writes"
    )
)]
pub(crate) fn set_bytes(native_mem: &NativeMemory, address: i64, len: usize, value: u8) {
    if len == 0 {
        return;
    }
    if native_mem.contains_range(address, len) {
        let data = vec![value; len];
        native_mem.write_bytes(address, &data);
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        let dst = std::ptr::with_exposed_provenance_mut::<u8>(addr);
        // SAFETY: Caller supplied a foreign native destination pointer and byte count via Unsafe.
        unsafe {
            std::ptr::write_bytes(dst, value, len);
        }
    }
}

/// Performs an atomic compare-and-exchange of `N` bytes in VM-managed native memory or foreign host
/// memory.
#[must_use]
pub(crate) fn compare_exchange<const N: usize>(
    native_mem: &NativeMemory,
    address: i64,
    expected: [u8; N],
    replacement: [u8; N],
) -> Option<[u8; N]> {
    if let Some(previous) = native_mem.compare_exchange(address, expected, replacement) {
        return Some(previous);
    }
    #[cfg(not(target_family = "wasm"))]
    if let Ok(addr) = usize::try_from(address)
        && addr >= MIN_FOREIGN_HOST_ADDRESS
    {
        use portable_atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};

        match N {
            1 => {
                let ptr = std::ptr::with_exposed_provenance_mut::<u8>(addr);
                // SAFETY: `addr` is a non-null foreign pointer; `AtomicU8` has alignment 1.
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
                return Some(out);
            }
            2 if addr.is_multiple_of(2) => {
                let ptr = std::ptr::with_exposed_provenance_mut::<u16>(addr);
                // SAFETY: `addr` is 2-byte aligned and points to caller-owned foreign memory.
                let atomic = unsafe { AtomicU16::from_ptr(ptr) };
                let exp = u16::from_ne_bytes([expected[0], expected[1]]);
                let rep = u16::from_ne_bytes([replacement[0], replacement[1]]);
                let prev = atomic
                    .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                    .unwrap_or_else(|v| v);
                let mut out = [0u8; N];
                out[..2].copy_from_slice(&prev.to_ne_bytes());
                return Some(out);
            }
            4 if addr.is_multiple_of(4) => {
                let ptr = std::ptr::with_exposed_provenance_mut::<u32>(addr);
                // SAFETY: `addr` is 4-byte aligned and points to caller-owned foreign memory.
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
                return Some(out);
            }
            8 if addr.is_multiple_of(8) => {
                let ptr = std::ptr::with_exposed_provenance_mut::<u64>(addr);
                // SAFETY: `addr` is 8-byte aligned and points to caller-owned foreign memory.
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
                return Some(out);
            }
            _ => {
                let _guard = UNALIGNED_CAS_LOCK.lock();
                let ptr = std::ptr::with_exposed_provenance_mut::<[u8; N]>(addr);
                // SAFETY: Caller supplied a foreign native pointer; unaligned read/write under lock.
                let prev = unsafe { std::ptr::read_unaligned(ptr) };
                if prev == expected {
                    // SAFETY: Same valid destination pointer.
                    unsafe {
                        std::ptr::write_unaligned(ptr, replacement);
                    }
                }
                return Some(prev);
            }
        }
    }
    None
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
            set_bytes(memory, address - 1, N + 2, 0xAB);
            write_bytes(memory, address, &first);
            assert_eq!(compare_exchange(memory, address, next, first), Some(first));
            assert_eq!(compare_exchange(memory, address, first, next), Some(first));
            assert_eq!(read_bytes(memory, address, N), next);
            assert_eq!(read_bytes(memory, address - 1, 1), [0xAB]);
            assert_eq!(
                read_bytes(memory, address + i64::try_from(N).expect("width"), 1),
                [0xAB]
            );
        }

        let memory = NativeMemory::new();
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
    fn test_foreign_host_read_write_and_cas() {
        let native_mem = NativeMemory::new();
        let mut backing = Box::new([0u64; 4]);
        let addr = i64::try_from(backing.as_mut_ptr().expose_provenance()).expect("host address");
        assert!(is_foreign_host_address(addr));
        assert!(!is_foreign_host_address(0));
        assert!(!is_foreign_host_address(42));

        write_i32(&native_mem, addr, 0x1234_5678);
        assert_eq!(read_i32(&native_mem, addr), Some(0x1234_5678));

        write_f64(&native_mem, addr + 8, std::f64::consts::PI);
        assert_eq!(read_f64(&native_mem, addr + 8), Some(std::f64::consts::PI));

        let prev = compare_exchange(
            &native_mem,
            addr,
            0x1234_5678i32.to_ne_bytes(),
            0x0BAD_F00Di32.to_ne_bytes(),
        );
        assert_eq!(prev, Some(0x1234_5678i32.to_ne_bytes()));
        assert_eq!(read_i32(&native_mem, addr), Some(0x0BAD_F00D));

        set_bytes(&native_mem, addr + 16, 8, 0xAA);
        assert_eq!(read_bytes(&native_mem, addr + 16, 8), vec![0xAA; 8]);
    }
}
