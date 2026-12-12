//! Native ABI downcall and upcall execution engine for Java FFM.
//!
//! Provides:
//! - A universal `global_asm!` downcall trampoline supporting `aarch64` (macOS Apple ABI and
//!   AAPCS64) and `x86_64` (System V and Win64) with arbitrary stack-argument frames, multi-register
//!   and HFA returns, GC safepoint detachment (`needs_transition`), and immediate `errno` /
//!   `GetLastError` / `WSAGetLastError` capture.
//! - A W^X executable upcall trampoline allocator backed by a shared `global_asm!` upcall entry
//!   that bridges both same-thread re-entrant callbacks (preserving `Thread.currentThread()` and
//!   confined `Arena` ownership) and foreign OS threads (`pthread_create`).

mod downcall;
#[cfg(test)]
mod tests;
#[cfg(not(target_family = "wasm"))]
mod trampoline;
mod upcall;

pub(crate) use downcall::invoke_downcall;
pub use downcall::invoke_raw_downcall;
#[cfg(not(target_family = "wasm"))]
pub use upcall::block_on_upcall;
#[cfg(not(target_family = "wasm"))]
pub(crate) use upcall::{
    UpcallCallback, invoke_upcall_static, register_upcall_stub, write_upcall_return_values,
};
pub(crate) use upcall::{UpcallStubSpec, create_upcall_linker_stub, free_upcall_stub};

use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::Result;

/// Storage type constants for `AArch64Architecture` (`jdk.internal.foreign.abi.aarch64`).
pub(crate) mod aarch64_storage {
    pub(crate) const INTEGER: i8 = 0;
    pub(crate) const VECTOR: i8 = 1;
    pub(crate) const STACK: i8 = 2;
    pub(crate) const PLACEHOLDER: i8 = 3;
}

/// Storage type constants for `X86_64Architecture` (`jdk.internal.foreign.abi.x64`).
pub(crate) mod x64_storage {
    pub(crate) const INTEGER: i8 = 0;
    pub(crate) const VECTOR: i8 = 1;
    pub(crate) const X87: i8 = 2;
    pub(crate) const STACK: i8 = 3;
    pub(crate) const PLACEHOLDER: i8 = 4;
}

/// Placeholder indices from `jdk.internal.foreign.abi.StubLocations`.
pub(crate) mod stub_locations {
    pub(crate) const TARGET_ADDRESS: i32 = 0;
    pub(crate) const RETURN_BUFFER: i32 = 1;
    pub(crate) const CAPTURED_STATE_BUFFER: i32 = 2;
}

/// Capturable state bit masks from `jdk.internal.foreign.abi.CapturableState`.
pub(crate) mod capture_mask {
    #[cfg(target_os = "windows")]
    pub(crate) const GET_LAST_ERROR: i32 = 1;
    #[cfg(target_os = "windows")]
    pub(crate) const WSA_GET_LAST_ERROR: i32 = 2;
    pub(crate) const ERRNO: i32 = 4;
}

/// Register and stack state marshalled across the native downcall assembly trampoline.
#[repr(C, align(16))]
#[derive(Debug)]
pub struct DowncallFrame {
    /// Target native function address.
    pub target: u64,
    /// Pointer to outgoing stack argument bytes (16-byte aligned length).
    pub stack_args_ptr: *const u8,
    /// Outgoing stack argument byte count (must be a multiple of 16).
    pub stack_args_len: usize,
    /// Architecture-specific extra word (on `x86_64` `SysV`: `rax` / XMM register count for varargs).
    pub extra: u64,
    /// Input GPRs:
    /// - `AArch64`: `[0..=8]` = `x0..=x8` (`x8` = indirect struct return pointer)
    /// - `x86_64` `SysV`: `[0]=rdi, [1]=rsi, [2]=rdx, [3]=rcx, [4]=r8, [5]=r9`
    /// - `x86_64` `Win64`: `[0]=rcx, [1]=rdx, [2]=r8, [3]=r9`
    pub gpr_in: [u64; 10],
    /// Output GPRs:
    /// - `AArch64`: `[0..=3]` = `x0..=x3`
    /// - `x86_64`: `[0]=rax, [1]=rdx`
    pub gpr_out: [u64; 4],
    /// Input 128-bit SIMD/FP registers (`q0..=q7` on `AArch64`, `xmm0..=xmm7` on `x86_64`).
    pub vec_in: [[u8; 16]; 8],
    /// Output 128-bit SIMD/FP registers (`q0..=q3` on `AArch64`, `xmm0..=xmm1` on `x86_64`).
    pub vec_out: [[u8; 16]; 4],
}

impl Default for DowncallFrame {
    fn default() -> Self {
        Self {
            target: 0,
            stack_args_ptr: std::ptr::null(),
            stack_args_len: 0,
            extra: 0,
            gpr_in: [0; 10],
            gpr_out: [0; 4],
            vec_in: [[0; 16]; 8],
            vec_out: [[0; 16]; 4],
        }
    }
}

/// Register and stack state saved by the native upcall assembly trampoline.
#[repr(C, align(16))]
#[derive(Debug)]
pub(crate) struct UpcallFrame {
    /// Pointer to the native caller's outgoing stack arguments.
    pub(crate) caller_sp: *const u8,
    pub(crate) _pad: u64,
    /// Incoming GPR arguments:
    /// - `AArch64`: `[0..=8]` = `x0..=x8`
    /// - `x86_64` `SysV`: `[0]=rdi, [1]=rsi, [2]=rdx, [3]=rcx, [4]=r8, [5]=r9`
    /// - `x86_64` `Win64`: `[0]=rcx, [1]=rdx, [2]=r8, [3]=r9`
    pub(crate) gpr_in: [u64; 10],
    /// Return GPR values (`x0..=x3` on `AArch64`, `rax/rdx` on `x86_64`).
    pub(crate) gpr_out: [u64; 4],
    /// Incoming 128-bit SIMD/FP registers (`q0..=q7` on `AArch64`, `xmm0..=xmm7` on `x86_64`).
    pub(crate) vec_in: [[u8; 16]; 8],
    /// Return 128-bit SIMD/FP registers (`q0..=q3` on `AArch64`, `xmm0..=xmm1` on `x86_64`).
    pub(crate) vec_out: [[u8; 16]; 4],
}

impl Default for UpcallFrame {
    fn default() -> Self {
        Self {
            caller_sp: std::ptr::null(),
            _pad: 0,
            gpr_in: [0; 10],
            gpr_out: [0; 4],
            vec_in: [[0; 16]; 8],
            vec_out: [[0; 16]; 4],
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
const _: () = {
    assert!(std::mem::offset_of!(DowncallFrame, target) == 0);
    assert!(std::mem::offset_of!(DowncallFrame, stack_args_ptr) == 8);
    assert!(std::mem::offset_of!(DowncallFrame, stack_args_len) == 16);
    assert!(std::mem::offset_of!(DowncallFrame, extra) == 24);
    assert!(std::mem::offset_of!(DowncallFrame, gpr_in) == 32);
    assert!(std::mem::offset_of!(DowncallFrame, gpr_out) == 112);
    assert!(std::mem::offset_of!(DowncallFrame, vec_in) == 144);
    assert!(std::mem::offset_of!(DowncallFrame, vec_out) == 272);
    assert!(size_of::<DowncallFrame>() == 336);

    assert!(std::mem::offset_of!(UpcallFrame, caller_sp) == 0);
    assert!(std::mem::offset_of!(UpcallFrame, gpr_in) == 16);
    assert!(std::mem::offset_of!(UpcallFrame, gpr_out) == 96);
    assert!(std::mem::offset_of!(UpcallFrame, vec_in) == 128);
    assert!(std::mem::offset_of!(UpcallFrame, vec_out) == 256);
    assert!(size_of::<UpcallFrame>() == 320);
};

// ---------------------------------------------------------------------------
// Shared ABI storage mapping & primitive value marshaling
// ---------------------------------------------------------------------------

/// Resolves a JDK 25 `critical(true)` `(Object base, long offset)` pair into a raw native address.
///
/// The caller MUST keep `base` rooted across the native downcall so the flat Immix array payload
/// remains live and pinned.
pub(crate) fn resolve_heap_or_native_address(base: &Value, offset: i64) -> Result<i64> {
    if base.is_null() {
        return Ok(offset);
    }
    let Value::Object(Some(gc_obj)) = base else {
        return Err(InternalError(format!(
            "expected heap array object or null for critical segment base, found {base}"
        )));
    };
    let slice = gc_obj.as_bytes_mut()?;
    let byte_offset = usize::try_from(offset)?;
    if byte_offset > slice.len() {
        return Err(InternalError(format!(
            "critical heap segment offset {byte_offset} exceeds array byte length {}",
            slice.len()
        )));
    }
    let raw_addr = slice.as_ptr().wrapping_add(byte_offset).expose_provenance();
    Ok(i64::try_from(raw_addr)?)
}

/// Maps an `OpenJDK` `VMStorage` integer register index to our `DowncallFrame`/`UpcallFrame` GPR slot.
#[must_use]
pub(crate) fn map_in_gpr_slot(reg_index: i32) -> Option<usize> {
    #[cfg(target_arch = "aarch64")]
    {
        usize::try_from(reg_index).ok().filter(|&idx| idx <= 8)
    }
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    {
        // X86_64Architecture$Regs: rax=0, rcx=1, rdx=2, rsi=6, rdi=7, r8=8, r9=9
        match reg_index {
            7 => Some(0), // rdi
            6 => Some(1), // rsi
            2 => Some(2), // rdx
            1 => Some(3), // rcx
            8 => Some(4), // r8
            9 => Some(5), // r9
            _ => None,
        }
    }
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    {
        // Win64: rcx=1, rdx=2, r8=8, r9=9
        match reg_index {
            1 => Some(0), // rcx
            2 => Some(1), // rdx
            8 => Some(2), // r8
            9 => Some(3), // r9
            _ => None,
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let _ = reg_index;
        None
    }
}

/// Maps an `OpenJDK` `VMStorage` return integer register index to our `gpr_out` slot.
#[must_use]
pub(crate) fn map_out_gpr_slot(reg_index: i32) -> Option<usize> {
    #[cfg(target_arch = "aarch64")]
    {
        usize::try_from(reg_index).ok().filter(|&idx| idx < 4)
    }
    #[cfg(target_arch = "x86_64")]
    {
        match reg_index {
            0 => Some(0), // rax
            2 => Some(1), // rdx
            _ => None,
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let _ = reg_index;
        None
    }
}

#[must_use]
fn storage_classes_for_host() -> (i8, i8, i8, i8) {
    #[cfg(target_arch = "aarch64")]
    {
        (
            aarch64_storage::INTEGER,
            aarch64_storage::VECTOR,
            aarch64_storage::STACK,
            aarch64_storage::PLACEHOLDER,
        )
    }
    #[cfg(target_arch = "x86_64")]
    {
        (
            x64_storage::INTEGER,
            x64_storage::VECTOR,
            x64_storage::STACK,
            x64_storage::PLACEHOLDER,
        )
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        (0, 1, 2, 3)
    }
}

/// Encodes a primitive Java [`Value`] into an 8-byte little-endian word for GPR / stack passing.
#[expect(clippy::cast_possible_truncation, reason = "Java byte/short narrowing")]
pub(crate) fn encode_value_u64(value: &Value, param_type: &str) -> Result<u64> {
    match value {
        Value::Int(v) => match param_type {
            "boolean" => Ok(u64::from(*v != 0)),
            "char" => Ok(u64::from(u16::try_from(*v & 0xFFFF).unwrap_or(0))),
            "byte" => Ok(i64::from(*v as i8).cast_unsigned()),
            "short" => Ok(i64::from(*v as i16).cast_unsigned()),
            _ => Ok(i64::from(*v).cast_unsigned()),
        },
        Value::Long(v) => Ok(v.cast_unsigned()),
        Value::Float(v) => Ok(u64::from(v.to_bits())),
        Value::Double(v) => Ok(v.to_bits()),
        other => Err(InternalError(format!(
            "unsupported native argument value {other} for Java type {param_type}"
        ))),
    }
}

/// Encodes a primitive Java [`Value`] into a 16-byte SIMD/FP register slot.
pub(crate) fn encode_value_vec16(value: &Value, param_type: &str) -> Result<[u8; 16]> {
    let mut reg = [0u8; 16];
    match value {
        Value::Float(v) => {
            reg[..4].copy_from_slice(&v.to_ne_bytes());
            Ok(reg)
        }
        Value::Double(v) => {
            reg[..8].copy_from_slice(&v.to_ne_bytes());
            Ok(reg)
        }
        Value::Int(_) | Value::Long(_) => {
            let word = encode_value_u64(value, param_type)?;
            reg[..8].copy_from_slice(&word.to_ne_bytes());
            Ok(reg)
        }
        other => Err(InternalError(format!(
            "unsupported native vector argument value {other} for Java type {param_type}"
        ))),
    }
}

/// Decodes a primitive Java [`Value`] from an 8-byte native word according to `java_type`.
#[expect(clippy::cast_possible_truncation)]
pub(crate) fn decode_value_from_u64(word: u64, java_type: &str) -> Result<Option<Value>> {
    match java_type {
        "void" => Ok(None),
        "boolean" => Ok(Some(Value::Int(i32::from((word & 0xFF) != 0)))),
        "byte" => Ok(Some(Value::Int(i32::from((word as u8).cast_signed())))),
        "short" => Ok(Some(Value::Int(i32::from((word as u16).cast_signed())))),
        "char" => Ok(Some(Value::Int(i32::from(word as u16)))),
        "int" => Ok(Some(Value::Int((word as u32).cast_signed()))),
        "long" => Ok(Some(Value::Long(word.cast_signed()))),
        "float" => Ok(Some(Value::Float(f32::from_bits(word as u32)))),
        "double" => Ok(Some(Value::Double(f64::from_bits(word)))),
        other => Err(InternalError(format!(
            "unsupported native primitive type: {other}"
        ))),
    }
}

/// Decodes a primitive Java [`Value`] from a 16-byte SIMD/FP register slot.
pub(crate) fn decode_value_from_vec16(reg: &[u8; 16], java_type: &str) -> Result<Option<Value>> {
    match java_type {
        "void" => Ok(None),
        "float" => {
            let bits = u32::from_ne_bytes([reg[0], reg[1], reg[2], reg[3]]);
            Ok(Some(Value::Float(f32::from_bits(bits))))
        }
        "double" => {
            let bits = u64::from_ne_bytes([
                reg[0], reg[1], reg[2], reg[3], reg[4], reg[5], reg[6], reg[7],
            ]);
            Ok(Some(Value::Double(f64::from_bits(bits))))
        }
        _ => {
            let word = u64::from_ne_bytes([
                reg[0], reg[1], reg[2], reg[3], reg[4], reg[5], reg[6], reg[7],
            ]);
            decode_value_from_u64(word, java_type)
        }
    }
}
