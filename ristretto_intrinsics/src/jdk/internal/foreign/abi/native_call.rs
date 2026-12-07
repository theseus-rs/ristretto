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

#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "FFM native linker invokes C function pointers and emits W^X upcall trampolines"
    )
)]
#![cfg_attr(
    all(
        target_arch = "x86_64",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ),
    expect(
        clippy::inline_asm_x86_intel_syntax,
        reason = "Rust inline assembly uses Intel syntax by default"
    )
)]

use crate::foreign_memory;
use crate::jdk::internal::foreign::abi::nativeentrypoint::{
    DowncallStub, MethodTypeDescriptor, VMStorageDescriptor,
};
use crate::native_library::FFM_SUPPORTED;
use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaError, NativeMemory, Result, Thread, VM};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};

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
pub(crate) struct DowncallFrame {
    /// Target native function address.
    pub(crate) target: u64,
    /// Pointer to outgoing stack argument bytes (16-byte aligned length).
    pub(crate) stack_args_ptr: *const u8,
    /// Outgoing stack argument byte count (must be a multiple of 16).
    pub(crate) stack_args_len: usize,
    /// Architecture-specific extra word (on `x86_64` `SysV`: `rax` / XMM register count for varargs).
    pub(crate) extra: u64,
    /// Input GPRs:
    /// - `AArch64`: `[0..=8]` = `x0..=x8` (`x8` = indirect struct return pointer)
    /// - `x86_64` `SysV`: `[0]=rdi, [1]=rsi, [2]=rdx, [3]=rcx, [4]=r8, [5]=r9`
    /// - `x86_64` `Win64`: `[0]=rcx, [1]=rdx, [2]=r8, [3]=r9`
    pub(crate) gpr_in: [u64; 10],
    /// Output GPRs:
    /// - `AArch64`: `[0..=3]` = `x0..=x3`
    /// - `x86_64`: `[0]=rax, [1]=rdx`
    pub(crate) gpr_out: [u64; 4],
    /// Input 128-bit SIMD/FP registers (`q0..=q7` on `AArch64`, `xmm0..=xmm7` on `x86_64`).
    pub(crate) vec_in: [[u8; 16]; 8],
    /// Output 128-bit SIMD/FP registers (`q0..=q3` on `AArch64`, `xmm0..=xmm1` on `x86_64`).
    pub(crate) vec_out: [[u8; 16]; 4],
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
// Architecture-specific naked_asm! trampolines (crate-mangled, zero global symbol collisions)
// ---------------------------------------------------------------------------

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
#[unsafe(naked)]
unsafe extern "C" fn downcall_trampoline(_frame: *mut DowncallFrame) {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-32]!",
        "str x19, [sp, #16]",
        "mov x29, sp",
        "mov x19, x0",
        "ldr x9, [x19, #16]",
        "cbz x9, 2f",
        "sub sp, sp, x9",
        "ldr x10, [x19, #8]",
        "mov x11, sp",
        "1:",
        "ldp x12, x13, [x10], #16",
        "stp x12, x13, [x11], #16",
        "subs x9, x9, #16",
        "b.ne 1b",
        "2:",
        "ldp q0, q1, [x19, #144]",
        "ldp q2, q3, [x19, #176]",
        "ldp q4, q5, [x19, #208]",
        "ldp q6, q7, [x19, #240]",
        "ldr x9, [x19, #0]",
        "ldp x0, x1, [x19, #32]",
        "ldp x2, x3, [x19, #48]",
        "ldp x4, x5, [x19, #64]",
        "ldp x6, x7, [x19, #80]",
        "ldr x8, [x19, #96]",
        "blr x9",
        "stp x0, x1, [x19, #112]",
        "stp x2, x3, [x19, #128]",
        "stp q0, q1, [x19, #272]",
        "stp q2, q3, [x19, #304]",
        "mov sp, x29",
        "ldr x19, [sp, #16]",
        "ldp x29, x30, [sp], #32",
        "ret",
    );
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
#[unsafe(naked)]
unsafe extern "C" fn upcall_trampoline() {
    core::arch::naked_asm!(
        "mov x9, sp",
        "stp x29, x30, [sp, #-16]!",
        "mov x29, sp",
        "sub sp, sp, #320",
        "str x9, [sp, #0]",
        "stp x0, x1, [sp, #16]",
        "stp x2, x3, [sp, #32]",
        "stp x4, x5, [sp, #48]",
        "stp x6, x7, [sp, #64]",
        "str x8, [sp, #80]",
        "stp q0, q1, [sp, #128]",
        "stp q2, q3, [sp, #160]",
        "stp q4, q5, [sp, #192]",
        "stp q6, q7, [sp, #224]",
        "mov x0, x16",
        "mov x1, sp",
        "bl {dispatch}",
        "ldp x0, x1, [sp, #96]",
        "ldp x2, x3, [sp, #112]",
        "ldp q0, q1, [sp, #256]",
        "ldp q2, q3, [sp, #288]",
        "add sp, sp, #320",
        "ldp x29, x30, [sp], #16",
        "ret",
        dispatch = sym upcall_dispatch,
    );
}

#[cfg(all(target_arch = "x86_64", any(target_os = "macos", target_os = "linux")))]
#[unsafe(naked)]
unsafe extern "C" fn downcall_trampoline(_frame: *mut DowncallFrame) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push r12",
        "mov rbx, rdi",
        "mov rcx, [rbx + 16]",
        "test rcx, rcx",
        "jz 2f",
        "sub rsp, rcx",
        "mov rsi, [rbx + 8]",
        "mov rdi, rsp",
        "shr rcx, 3",
        "cld",
        "rep movsq",
        "2:",
        "movdqa xmm0, [rbx + 144]",
        "movdqa xmm1, [rbx + 160]",
        "movdqa xmm2, [rbx + 176]",
        "movdqa xmm3, [rbx + 192]",
        "movdqa xmm4, [rbx + 208]",
        "movdqa xmm5, [rbx + 224]",
        "movdqa xmm6, [rbx + 240]",
        "movdqa xmm7, [rbx + 256]",
        "mov r11, [rbx + 0]",
        "mov rax, [rbx + 24]",
        "mov rdi, [rbx + 32]",
        "mov rsi, [rbx + 40]",
        "mov rdx, [rbx + 48]",
        "mov rcx, [rbx + 56]",
        "mov r8,  [rbx + 64]",
        "mov r9,  [rbx + 72]",
        "call r11",
        "mov [rbx + 112], rax",
        "mov [rbx + 120], rdx",
        "movdqa [rbx + 272], xmm0",
        "movdqa [rbx + 288], xmm1",
        "lea rsp, [rbp - 16]",
        "pop r12",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

#[cfg(all(target_arch = "x86_64", any(target_os = "macos", target_os = "linux")))]
#[unsafe(naked)]
unsafe extern "C" fn upcall_trampoline() {
    core::arch::naked_asm!(
        "lea r11, [rsp + 8]",
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 320",
        "mov [rsp + 0], r11",
        "mov [rsp + 16], rdi",
        "mov [rsp + 24], rsi",
        "mov [rsp + 32], rdx",
        "mov [rsp + 40], rcx",
        "mov [rsp + 48], r8",
        "mov [rsp + 56], r9",
        "movdqa [rsp + 128], xmm0",
        "movdqa [rsp + 144], xmm1",
        "movdqa [rsp + 160], xmm2",
        "movdqa [rsp + 176], xmm3",
        "movdqa [rsp + 192], xmm4",
        "movdqa [rsp + 208], xmm5",
        "movdqa [rsp + 224], xmm6",
        "movdqa [rsp + 240], xmm7",
        "mov rdi, r10",
        "mov rsi, rsp",
        "call {dispatch}",
        "mov rax, [rsp + 96]",
        "mov rdx, [rsp + 104]",
        "movdqa xmm0, [rsp + 256]",
        "movdqa xmm1, [rsp + 272]",
        "add rsp, 320",
        "pop rbp",
        "ret",
        dispatch = sym upcall_dispatch,
    );
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[unsafe(naked)]
unsafe extern "C" fn downcall_trampoline(_frame: *mut DowncallFrame) {
    core::arch::naked_asm!(
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push rsi",
        "push rdi",
        "push r12",
        "mov rbx, rcx",
        "mov rcx, [rbx + 16]",
        "cmp rcx, 32",
        "jae 1f",
        "mov rcx, 32",
        "1:",
        "sub rsp, rcx",
        "mov rax, [rbx + 16]",
        "test rax, rax",
        "jz 2f",
        "mov rsi, [rbx + 8]",
        "mov rdi, rsp",
        "mov rcx, rax",
        "shr rcx, 3",
        "cld",
        "rep movsq",
        "2:",
        "movdqa xmm0, [rbx + 144]",
        "movdqa xmm1, [rbx + 160]",
        "movdqa xmm2, [rbx + 176]",
        "movdqa xmm3, [rbx + 192]",
        "mov r11, [rbx + 0]",
        "mov rcx, [rbx + 32]",
        "mov rdx, [rbx + 40]",
        "mov r8,  [rbx + 48]",
        "mov r9,  [rbx + 56]",
        "call r11",
        "mov [rbx + 112], rax",
        "mov [rbx + 120], rdx",
        "movdqa [rbx + 272], xmm0",
        "movdqa [rbx + 288], xmm1",
        "lea rsp, [rbp - 32]",
        "pop r12",
        "pop rdi",
        "pop rsi",
        "pop rbx",
        "pop rbp",
        "ret",
    );
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[unsafe(naked)]
unsafe extern "C" fn upcall_trampoline() {
    core::arch::naked_asm!(
        "lea r11, [rsp + 8]",
        "push rbp",
        "mov rbp, rsp",
        "sub rsp, 352",
        "mov [rsp + 32], r11",
        "mov [rsp + 48], rcx",
        "mov [rsp + 56], rdx",
        "mov [rsp + 64], r8",
        "mov [rsp + 72], r9",
        "movdqa [rsp + 160], xmm0",
        "movdqa [rsp + 176], xmm1",
        "movdqa [rsp + 192], xmm2",
        "movdqa [rsp + 208], xmm3",
        "mov rcx, r10",
        "lea rdx, [rsp + 32]",
        "call {dispatch}",
        "mov rax, [rsp + 128]",
        "mov rdx, [rsp + 136]",
        "movdqa xmm0, [rsp + 288]",
        "movdqa xmm1, [rsp + 304]",
        "add rsp, 352",
        "pop rbp",
        "ret",
        dispatch = sym upcall_dispatch,
    );
}

// ---------------------------------------------------------------------------
// Active downcall thread stack (re-entrant same-thread upcall preservation)
// ---------------------------------------------------------------------------

thread_local! {
    static ACTIVE_DOWNCALL_THREADS: RefCell<Vec<(usize, Arc<dyn Any + Send + Sync>)>> =
        const { RefCell::new(Vec::new()) };
}

struct ActiveDowncallGuard;

impl ActiveDowncallGuard {
    fn push<T: Thread + 'static>(vm_key: usize, thread: Arc<T>) -> Self {
        ACTIVE_DOWNCALL_THREADS.with(|cell| {
            cell.borrow_mut().push((vm_key, thread));
        });
        Self
    }
}

impl Drop for ActiveDowncallGuard {
    fn drop(&mut self) {
        ACTIVE_DOWNCALL_THREADS.with(|cell| {
            let _ = cell.borrow_mut().pop();
        });
    }
}

/// Looks up the active calling Java thread for `vm_key` on the current OS thread, if any.
pub(crate) fn current_downcall_thread<T: Thread + 'static>(vm_key: usize) -> Option<Arc<T>> {
    ACTIVE_DOWNCALL_THREADS.with(|cell| {
        let arc = cell
            .borrow()
            .iter()
            .rev()
            .find(|(key, _)| *key == vm_key)
            .and_then(|(_, thread)| thread.downcast_ref::<T>().map(|_| Arc::clone(thread)))?;
        Arc::downcast::<T>(arc).ok()
    })
}

// ---------------------------------------------------------------------------
// Call state capture (errno / GetLastError / WSAGetLastError)
// ---------------------------------------------------------------------------

#[cfg(all(not(target_family = "wasm"), target_os = "windows"))]
unsafe extern "system" {
    fn GetLastError() -> u32;
    fn WSAGetLastError() -> i32;
}

#[cfg(all(not(target_family = "wasm"), target_os = "windows"))]
unsafe extern "C" {
    fn _errno() -> *mut i32;
}

/// Captures host thread-local error state immediately after a native call returns.
///
/// Must be called before any operation that might modify `errno` or `GetLastError`.
#[cfg(not(target_family = "wasm"))]
#[inline]
pub(crate) fn capture_call_state_raw(mask: i32) -> (i32, i32, i32) {
    if mask == 0 {
        return (0, 0, 0);
    }
    #[cfg(target_os = "macos")]
    {
        let errno = if mask & capture_mask::ERRNO != 0 {
            // SAFETY: `__error()` returns a valid thread-local pointer to `errno`.
            unsafe { *libc::__error() }
        } else {
            0
        };
        (0, 0, errno)
    }
    #[cfg(target_os = "linux")]
    {
        let errno = if mask & capture_mask::ERRNO != 0 {
            // SAFETY: `__errno_location()` returns a valid thread-local pointer to `errno`.
            unsafe { *libc::__errno_location() }
        } else {
            0
        };
        (0, 0, errno)
    }
    #[cfg(target_os = "windows")]
    {
        let last_error = if mask & capture_mask::GET_LAST_ERROR != 0 {
            // SAFETY: Reading Win32 thread-local last error is always safe.
            unsafe { GetLastError().cast_signed() }
        } else {
            0
        };
        let wsa_error = if mask & capture_mask::WSA_GET_LAST_ERROR != 0 {
            // SAFETY: Reading Winsock thread-local last error is always safe.
            unsafe { WSAGetLastError() }
        } else {
            0
        };
        let errno = if mask & capture_mask::ERRNO != 0 {
            // SAFETY: `_errno()` returns a valid thread-local CRT pointer (checked non-null).
            unsafe {
                let ptr = _errno();
                if ptr.is_null() { 0 } else { *ptr }
            }
        } else {
            0
        };
        (last_error, wsa_error, errno)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        (0, 0, 0)
    }
}

/// Writes previously captured OS call state to the Java caller's capture-state buffer.
pub(crate) fn write_captured_call_state(
    native_mem: &NativeMemory,
    mask: i32,
    dst_addr: i64,
    captured: (i32, i32, i32),
) -> Result<()> {
    if mask == 0 || dst_addr == 0 {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        let (last_error, wsa_error, errno) = captured;
        if mask & capture_mask::GET_LAST_ERROR != 0 {
            foreign_memory::write_i32(native_mem, dst_addr, last_error)?;
        }
        if mask & capture_mask::WSA_GET_LAST_ERROR != 0 {
            foreign_memory::write_i32(native_mem, dst_addr + 4, wsa_error)?;
        }
        if mask & capture_mask::ERRNO != 0 {
            foreign_memory::write_i32(native_mem, dst_addr + 8, errno)?;
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let (_last_error, _wsa_error, errno) = captured;
        if mask & capture_mask::ERRNO != 0 {
            foreign_memory::write_i32(native_mem, dst_addr, errno)?;
        }
    }
    Ok(())
}

/// Invokes a prepared [`DowncallFrame`] through the native assembly trampoline, handling GC
/// safepoint detachment, active-thread TLS registration for re-entrant upcalls, and immediate
/// capture of thread-local OS error state.
///
/// # Errors
///
/// Returns `UnsupportedOperationException` on targets without native FFM support.
pub(crate) fn invoke_raw_downcall<T: Thread + 'static>(
    thread: &Arc<T>,
    frame: &mut DowncallFrame,
    needs_transition: bool,
    captured_state_mask: i32,
    captured_state_addr: i64,
) -> Result<()> {
    if !FFM_SUPPORTED {
        return Err(JavaError::UnsupportedOperationException(
            "Native FFM downcalls are not supported on this target".to_string(),
        )
        .into());
    }
    if frame.target == 0 {
        return Err(JavaError::NullPointerException(Some(
            "Native target address is null".to_string(),
        ))
        .into());
    }

    #[cfg(all(
        not(target_family = "wasm"),
        any(target_arch = "aarch64", target_arch = "x86_64"),
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    {
        let vm = thread.vm()?;
        let vm_key = Arc::as_ptr(&vm).cast::<()>().addr();
        let _active_guard = ActiveDowncallGuard::push(vm_key, Arc::clone(thread));
        let mut captured = (0i32, 0i32, 0i32);
        let frame_ptr = std::ptr::from_mut(frame);

        if needs_transition {
            thread.detach_gc_scope(&mut || {
                // SAFETY: `frame_ptr` points to a valid `DowncallFrame` with a 16-byte-aligned
                // stack argument buffer and non-null native function pointer supplied by FFM.
                unsafe {
                    downcall_trampoline(frame_ptr);
                }
                captured = capture_call_state_raw(captured_state_mask);
            });
        } else {
            // SAFETY: Same as above; critical downcall remains attached to GC for pinned heap access.
            unsafe {
                downcall_trampoline(frame_ptr);
            }
            captured = capture_call_state_raw(captured_state_mask);
        }

        if captured_state_mask != 0 && captured_state_addr != 0 {
            write_captured_call_state(
                vm.native_memory(),
                captured_state_mask,
                captured_state_addr,
                captured,
            )?;
        }
        Ok(())
    }

    #[cfg(not(all(
        not(target_family = "wasm"),
        any(target_arch = "aarch64", target_arch = "x86_64"),
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    )))]
    {
        let _ = (
            thread,
            frame,
            needs_transition,
            captured_state_mask,
            captured_state_addr,
        );
        Err(JavaError::UnsupportedOperationException(
            "Native FFM downcalls are not supported on this target".to_string(),
        )
        .into())
    }
}

// ---------------------------------------------------------------------------
// High-level NativeEntryPoint downcall marshalling (JDK 21 / 25)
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
fn encode_value_u64(value: &Value, param_type: &str) -> Result<u64> {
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
fn encode_value_vec16(value: &Value, param_type: &str) -> Result<[u8; 16]> {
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

/// Executes a `NativeEntryPoint` downcall (called from `MethodHandle.linkToNative`).
///
/// # Errors
///
/// Returns an error if arguments do not match the stub descriptor or if the host target is
/// unsupported.
#[expect(clippy::too_many_lines)]
pub(crate) fn invoke_downcall<T: Thread + 'static>(
    thread: &Arc<T>,
    stub: &DowncallStub,
    arguments: &[Value],
) -> Result<Option<Value>> {
    if arguments.len() != stub.argument_moves.len() {
        return Err(InternalError(format!(
            "downcall expected {} arguments, got {}",
            stub.argument_moves.len(),
            arguments.len()
        )));
    }

    let (int_type, vec_type, stack_type, placeholder_type) = storage_classes_for_host();
    let mut frame = DowncallFrame::default();
    let mut return_buffer_addr: i64 = 0;
    let mut captured_state_addr: i64 = 0;
    let mut stack_writes: Vec<(usize, Vec<u8>)> = Vec::new();
    let shadow_space = usize::try_from(stub.abi.shadow_space)?;
    let mut max_stack_end = shadow_space;
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    let mut explicit_rax_set = false;
    #[cfg(not(all(target_arch = "x86_64", not(target_os = "windows"))))]
    let explicit_rax_set = false;
    let mut max_vec_regs_used: u64 = 0;

    let mut i = 0;
    while i < stub.argument_moves.len() {
        let idx = i;
        let Some(&Some(storage)) = stub.argument_moves.get(idx) else {
            i += 1;
            continue;
        };

        let param_type = stub
            .method_type
            .parameters
            .get(idx)
            .map_or("long", String::as_str);

        let Some(arg_i) = arguments.get(idx) else {
            return Err(InternalError(format!("missing downcall argument {idx}")));
        };

        // Detect JDK 25 `critical(true)` heap-access `(Object base, long offset)` pair:
        // `argument_moves[i]` carries the target `VMStorage` on `java.lang.Object`, and
        // `argument_moves[i + 1]` is `None` on the paired `long` offset.
        let (value, resolved_type, advance) = if param_type == "java.lang.Object"
            && stub
                .argument_moves
                .get(idx + 1)
                .is_some_and(Option::is_none)
        {
            let Some(offset_arg) = arguments.get(idx + 1) else {
                return Err(InternalError(format!(
                    "missing critical heap offset argument {}",
                    idx + 1
                )));
            };
            let offset = offset_arg.as_i64()?;
            let addr = resolve_heap_or_native_address(arg_i, offset)?;
            (Value::Long(addr), "long", 2)
        } else {
            (arg_i.clone(), param_type, 1)
        };

        if storage.storage_type == placeholder_type {
            let addr = value.as_i64()?;
            match storage.index_or_offset {
                stub_locations::TARGET_ADDRESS => {
                    frame.target = addr.cast_unsigned();
                }
                stub_locations::RETURN_BUFFER => {
                    return_buffer_addr = addr;
                }
                stub_locations::CAPTURED_STATE_BUFFER => {
                    captured_state_addr = addr;
                }
                other => {
                    return Err(InternalError(format!(
                        "unsupported downcall placeholder storage index: {other}"
                    )));
                }
            }
        } else if storage.storage_type == int_type {
            let word = encode_value_u64(&value, resolved_type)?;
            #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
            if storage.index_or_offset == 0 {
                // SysV variadic XMM count passed explicitly in `rax`.
                frame.extra = word;
                explicit_rax_set = true;
                i += advance;
                continue;
            }
            let Some(slot) = map_in_gpr_slot(storage.index_or_offset) else {
                return Err(InternalError(format!(
                    "unsupported input GPR register index: {}",
                    storage.index_or_offset
                )));
            };
            let Some(gpr) = frame.gpr_in.get_mut(slot) else {
                return Err(InternalError(format!(
                    "input GPR slot out of range: {slot}"
                )));
            };
            *gpr = word;
        } else if storage.storage_type == vec_type {
            let idx = usize::try_from(storage.index_or_offset).map_err(|_| {
                InternalError(format!(
                    "invalid vector register index: {}",
                    storage.index_or_offset
                ))
            })?;
            let Some(vec_slot) = frame.vec_in.get_mut(idx) else {
                return Err(InternalError(format!(
                    "vector register index out of range: {idx}"
                )));
            };
            *vec_slot = encode_value_vec16(&value, resolved_type)?;
            max_vec_regs_used = max_vec_regs_used.max((idx as u64) + 1);
        } else if storage.storage_type == stack_type {
            let offset = usize::try_from(storage.index_or_offset).map_err(|_| {
                InternalError(format!(
                    "invalid stack argument offset: {}",
                    storage.index_or_offset
                ))
            })?;
            // VMStorage offsets start at the first stack argument, after the ABI home area.
            let offset = shadow_space + offset;
            let slot_size = if storage.segment_mask_or_size > 0 {
                usize::try_from(storage.segment_mask_or_size).unwrap_or(8)
            } else {
                8
            };
            let word = encode_value_u64(&value, resolved_type)?;
            let word_bytes = word.to_ne_bytes();
            let write_len = slot_size.min(8);
            let mut bytes = vec![0u8; slot_size];
            if let (Some(dst), Some(src)) =
                (bytes.get_mut(..write_len), word_bytes.get(..write_len))
            {
                dst.copy_from_slice(src);
            }
            max_stack_end = max_stack_end.max(offset + slot_size);
            stack_writes.push((offset, bytes));
        } else {
            return Err(InternalError(format!(
                "unsupported downcall VMStorage type: {}",
                storage.storage_type
            )));
        }

        i += advance;
    }

    if !explicit_rax_set {
        frame.extra = max_vec_regs_used;
    }

    let aligned_stack_len = max_stack_end.div_ceil(16) * 16;
    let mut stack_buf = vec![0u8; aligned_stack_len];
    for (offset, bytes) in stack_writes {
        if let Some(dst) = stack_buf.get_mut(offset..offset + bytes.len()) {
            dst.copy_from_slice(&bytes);
        }
    }
    if aligned_stack_len > 0 {
        frame.stack_args_ptr = stack_buf.as_ptr();
        frame.stack_args_len = aligned_stack_len;
    }

    invoke_raw_downcall(
        thread,
        &mut frame,
        stub.needs_transition,
        stub.captured_state_mask,
        captured_state_addr,
    )?;

    if stub.needs_return_buffer {
        let vm = thread.vm()?;
        let native_mem = vm.native_memory();
        let mut buf_offset = 0i64;
        for ret_move in &stub.return_moves {
            let Some(storage) = ret_move else {
                continue;
            };
            if storage.storage_type == int_type {
                let slot = map_out_gpr_slot(storage.index_or_offset).ok_or_else(|| {
                    InternalError(format!(
                        "unsupported return GPR index: {}",
                        storage.index_or_offset
                    ))
                })?;
                let Some(&word) = frame.gpr_out.get(slot) else {
                    return Err(InternalError(format!(
                        "return GPR slot out of range: {slot}"
                    )));
                };
                foreign_memory::write_bytes(
                    native_mem,
                    return_buffer_addr + buf_offset,
                    &word.to_ne_bytes(),
                )?;
                buf_offset += 8;
            } else if storage.storage_type == vec_type {
                let idx = usize::try_from(storage.index_or_offset).map_err(|_| {
                    InternalError(format!(
                        "invalid return vector register index: {}",
                        storage.index_or_offset
                    ))
                })?;
                let Some(vec_slot) = frame.vec_out.get(idx) else {
                    return Err(InternalError(format!(
                        "return vector register index out of range: {idx}"
                    )));
                };
                foreign_memory::write_bytes(native_mem, return_buffer_addr + buf_offset, vec_slot)?;
                buf_offset += 16;
            } else {
                return Err(InternalError(format!(
                    "unsupported return VMStorage type: {}",
                    storage.storage_type
                )));
            }
        }
        return Ok(None);
    }

    let Some(Some(ret_storage)) = stub.return_moves.first() else {
        return Ok(None);
    };

    if ret_storage.storage_type == int_type {
        let slot = map_out_gpr_slot(ret_storage.index_or_offset).ok_or_else(|| {
            InternalError(format!(
                "unsupported return GPR index: {}",
                ret_storage.index_or_offset
            ))
        })?;
        let Some(&word) = frame.gpr_out.get(slot) else {
            return Err(InternalError(format!(
                "return GPR slot out of range: {slot}"
            )));
        };
        decode_value_from_u64(word, &stub.method_type.return_type)
    } else if ret_storage.storage_type == vec_type {
        let idx = usize::try_from(ret_storage.index_or_offset).map_err(|_| {
            InternalError(format!(
                "invalid return vector register index: {}",
                ret_storage.index_or_offset
            ))
        })?;
        let Some(vec_slot) = frame.vec_out.get(idx) else {
            return Err(InternalError(format!(
                "return vector register index out of range: {idx}"
            )));
        };
        decode_value_from_vec16(vec_slot, &stub.method_type.return_type)
    } else {
        Err(InternalError(format!(
            "unsupported return VMStorage type: {}",
            ret_storage.storage_type
        )))
    }
}

// ---------------------------------------------------------------------------
// W^X executable trampoline allocator & per-VM UpcallRegistry
// ---------------------------------------------------------------------------

/// Type-erased callback invoked from `upcall_dispatch`.
pub(crate) type UpcallCallback = dyn Fn(&mut UpcallFrame) + Send + Sync;

#[cfg(all(not(target_family = "wasm"), target_os = "macos"))]
unsafe extern "C" {
    #[cfg(target_arch = "aarch64")]
    fn pthread_jit_write_protect_np(enabled: libc::c_int);
    fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
}

#[cfg(all(not(target_family = "wasm"), target_os = "windows"))]
unsafe extern "system" {
    fn VirtualAlloc(
        lp_address: *mut core::ffi::c_void,
        dw_size: usize,
        fl_allocation_type: u32,
        fl_protect: u32,
    ) -> *mut core::ffi::c_void;
    fn VirtualProtect(
        lp_address: *mut core::ffi::c_void,
        dw_size: usize,
        fl_new_protect: u32,
        lpfl_old_protect: *mut u32,
    ) -> i32;
    fn VirtualFree(lp_address: *mut core::ffi::c_void, dw_size: usize, dw_free_type: u32) -> i32;
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
    fn FlushInstructionCache(
        h_process: *mut core::ffi::c_void,
        lp_base_address: *const core::ffi::c_void,
        dw_size: usize,
    ) -> i32;
}

/// Owned W^X executable page holding a single per-stub upcall trampoline.
#[cfg(not(target_family = "wasm"))]
struct ExecutableTrampoline {
    ptr: *mut u8,
    size: usize,
}

#[cfg(not(target_family = "wasm"))]
// SAFETY: Executable code pages are immutable once made RX and are freed only on Drop.
unsafe impl Send for ExecutableTrampoline {}
#[cfg(not(target_family = "wasm"))]
// SAFETY: Executable code pages are immutable once made RX and are freed only on Drop.
unsafe impl Sync for ExecutableTrampoline {}

#[cfg(not(target_family = "wasm"))]
impl ExecutableTrampoline {
    fn allocate(stub_id: u64) -> Option<Self> {
        let code = encode_trampoline_bytes(stub_id);
        if code.is_empty() {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            Self::allocate_macos(&code)
        }
        #[cfg(target_os = "linux")]
        {
            Self::allocate_linux(&code)
        }
        #[cfg(target_os = "windows")]
        {
            Self::allocate_windows(&code)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            None
        }
    }

    #[cfg(target_os = "macos")]
    fn allocate_macos(code: &[u8]) -> Option<Self> {
        const MAP_JIT: libc::c_int = 0x0800;
        let page_size = 16_384usize;
        // SAFETY: Requesting anonymous RWX+MAP_JIT memory on macOS (W^X enforced via
        // `pthread_jit_write_protect_np` on Apple Silicon).
        let mut mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page_size,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | MAP_JIT,
                -1,
                0,
            )
        };
        let used_map_jit = mapped != libc::MAP_FAILED;
        if !used_map_jit {
            // SAFETY: Fallback anonymous RW mapping when `MAP_JIT` is unavailable.
            mapped = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    page_size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if mapped == libc::MAP_FAILED {
                return None;
            }
        }
        let ptr = mapped.cast::<u8>();
        #[cfg(target_arch = "aarch64")]
        if used_map_jit {
            // SAFETY: Per-thread W^X toggle to writable before emitting trampoline bytes.
            unsafe {
                pthread_jit_write_protect_np(0);
            }
        }
        // SAFETY: `ptr` points to a fresh anonymous page of `page_size >= code.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
        }
        #[cfg(target_arch = "aarch64")]
        if used_map_jit {
            // SAFETY: Restore per-thread W^X executable protection immediately after write.
            unsafe {
                pthread_jit_write_protect_np(1);
            }
        }
        if !used_map_jit {
            // SAFETY: Flipping the newly written page from RW to RX.
            let prot_res =
                unsafe { libc::mprotect(mapped, page_size, libc::PROT_READ | libc::PROT_EXEC) };
            if prot_res != 0 {
                // SAFETY: Releasing the failed anonymous mapping.
                unsafe {
                    libc::munmap(mapped, page_size);
                }
                return None;
            }
        }
        // SAFETY: Flush instruction cache for the newly emitted trampoline bytes.
        unsafe {
            sys_icache_invalidate(mapped, code.len());
        }
        Some(Self {
            ptr,
            size: page_size,
        })
    }

    #[cfg(target_os = "linux")]
    fn allocate_linux(code: &[u8]) -> Option<Self> {
        let page_size = 4096usize;
        // SAFETY: Requesting anonymous RW memory page.
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return None;
        }
        let ptr = mapped.cast::<u8>();
        // SAFETY: `ptr` points to a fresh anonymous page of `page_size >= code.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
        }
        // SAFETY: Transitioning page from RW to RX (W^X).
        let prot_res =
            unsafe { libc::mprotect(mapped, page_size, libc::PROT_READ | libc::PROT_EXEC) };
        if prot_res != 0 {
            // SAFETY: Releasing the failed anonymous mapping.
            unsafe {
                libc::munmap(mapped, page_size);
            }
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: Flush data and instruction caches for the newly written trampoline.
            unsafe {
                let mut addr = ptr.addr();
                let end = addr + code.len();
                while addr < end {
                    core::arch::asm!("dc cvau, {0}", in(reg) addr, options(nostack));
                    addr += 16;
                }
                core::arch::asm!("dsb ish", options(nostack));
                let mut addr = ptr.addr();
                while addr < end {
                    core::arch::asm!("ic ivau, {0}", in(reg) addr, options(nostack));
                    addr += 16;
                }
                core::arch::asm!("dsb ish", "isb", options(nostack));
            }
        }
        Some(Self {
            ptr,
            size: page_size,
        })
    }

    #[cfg(target_os = "windows")]
    fn allocate_windows(code: &[u8]) -> Option<Self> {
        const MEM_COMMIT_RESERVE: u32 = 0x3000;
        const PAGE_READWRITE: u32 = 0x04;
        const PAGE_EXECUTE_READ: u32 = 0x20;
        let page_size = 4096usize;
        // SAFETY: Requesting anonymous RW page from Win32.
        let mapped = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                page_size,
                MEM_COMMIT_RESERVE,
                PAGE_READWRITE,
            )
        };
        if mapped.is_null() {
            return None;
        }
        let ptr = mapped.cast::<u8>();
        // SAFETY: `ptr` is valid for `page_size >= code.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), ptr, code.len());
        }
        let mut old_protect = 0u32;
        // SAFETY: Transitioning page from RW to RX (W^X).
        let prot_res =
            unsafe { VirtualProtect(mapped, page_size, PAGE_EXECUTE_READ, &raw mut old_protect) };
        if prot_res == 0 {
            const MEM_RELEASE: u32 = 0x8000;
            // SAFETY: Releasing the failed `VirtualAlloc` region.
            unsafe {
                VirtualFree(mapped, 0, MEM_RELEASE);
            }
            return None;
        }
        // SAFETY: Flush instruction cache for the trampoline.
        unsafe {
            FlushInstructionCache(GetCurrentProcess(), mapped, code.len());
        }
        Some(Self {
            ptr,
            size: page_size,
        })
    }

    #[expect(clippy::cast_possible_wrap, reason = "pointer address to Java long")]
    fn address(&self) -> i64 {
        self.ptr.expose_provenance() as i64
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for ExecutableTrampoline {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        // SAFETY: `self.ptr` and `self.size` came directly from `libc::mmap`.
        unsafe {
            libc::munmap(self.ptr.cast::<libc::c_void>(), self.size);
        }
        #[cfg(target_os = "windows")]
        {
            const MEM_RELEASE: u32 = 0x8000;
            // SAFETY: `self.ptr` came directly from `VirtualAlloc`.
            unsafe {
                VirtualFree(self.ptr.cast::<core::ffi::c_void>(), 0, MEM_RELEASE);
            }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn encode_trampoline_bytes(stub_id: u64) -> Vec<u8> {
    #[cfg(all(
        target_arch = "aarch64",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    {
        let entry = (upcall_trampoline as *const ()).addr() as u64;
        let mut buf = Vec::with_capacity(32);
        // ldr x16, #16  (PC+16 -> stub_id)
        buf.extend_from_slice(&0x5800_0090u32.to_le_bytes());
        // ldr x17, #20  (PC+20 -> entry; instruction is at +4 so +4+20=+24)
        buf.extend_from_slice(&0x5800_00B1u32.to_le_bytes());
        // br x17
        buf.extend_from_slice(&0xD61F_0220u32.to_le_bytes());
        // brk #0
        buf.extend_from_slice(&0xD420_0000u32.to_le_bytes());
        buf.extend_from_slice(&stub_id.to_le_bytes());
        buf.extend_from_slice(&entry.to_le_bytes());
        buf
    }
    #[cfg(all(
        target_arch = "x86_64",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    {
        let entry = (upcall_trampoline as *const ()).addr() as u64;
        let mut buf = Vec::with_capacity(23);
        // movabs r10, stub_id
        buf.extend_from_slice(&[0x49, 0xBA]);
        buf.extend_from_slice(&stub_id.to_le_bytes());
        // movabs r11, entry
        buf.extend_from_slice(&[0x49, 0xBB]);
        buf.extend_from_slice(&entry.to_le_bytes());
        // jmp r11
        buf.extend_from_slice(&[0x41, 0xFF, 0xE3]);
        buf
    }
    #[cfg(not(all(
        any(target_arch = "aarch64", target_arch = "x86_64"),
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    )))]
    {
        let _ = stub_id;
        Vec::new()
    }
}

struct RegisteredUpcall {
    stub_id: u64,
    #[cfg(not(target_family = "wasm"))]
    _trampoline: ExecutableTrampoline,
    _callback: Arc<UpcallCallback>,
}

/// Global dispatch map holding only [`Weak`] references to per-VM upcall callbacks so dropping a
/// VM immediately releases every upcall GC root with zero memory leaks.
static UPCALL_DISPATCH_TABLE: LazyLock<parking_lot::RwLock<HashMap<u64, Weak<UpcallCallback>>>> =
    LazyLock::new(|| parking_lot::RwLock::new(HashMap::new()));

static NEXT_UPCALL_ID: portable_atomic::AtomicU64 = portable_atomic::AtomicU64::new(1);

/// Per-VM owner of live upcall trampolines and their GC-rooted target callbacks.
#[derive(Default)]
pub(crate) struct UpcallRegistry {
    stubs: parking_lot::Mutex<HashMap<i64, RegisteredUpcall>>,
}

impl std::fmt::Debug for UpcallRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpcallRegistry")
            .field("count", &self.stubs.lock().len())
            .finish()
    }
}

impl Drop for UpcallRegistry {
    fn drop(&mut self) {
        let entries = std::mem::take(&mut *self.stubs.lock());
        if !entries.is_empty() {
            let mut global = UPCALL_DISPATCH_TABLE.write();
            for entry in entries.into_values() {
                global.remove(&entry.stub_id);
            }
        }
    }
}

/// Registers an upcall callback in the VM's [`UpcallRegistry`] and returns a callable native C
/// function pointer address (or `0` if allocation failed or FFM is unsupported).
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "non-wasm targets perform fallible VM resource lookup"
    )
)]
pub(crate) fn register_upcall_stub<V: VM + ?Sized>(
    vm: &V,
    callback: Arc<UpcallCallback>,
) -> Result<i64> {
    if !FFM_SUPPORTED {
        return Ok(0);
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let stub_id = NEXT_UPCALL_ID.fetch_add(1, portable_atomic::Ordering::Relaxed);
        let Some(trampoline) = ExecutableTrampoline::allocate(stub_id) else {
            return Ok(0);
        };
        let code_addr = trampoline.address();
        let registry = vm.resource_manager().get_or_init(UpcallRegistry::default)?;
        UPCALL_DISPATCH_TABLE
            .write()
            .insert(stub_id, Arc::downgrade(&callback));
        registry.stubs.lock().insert(
            code_addr,
            RegisteredUpcall {
                stub_id,
                _trampoline: trampoline,
                _callback: callback,
            },
        );
        Ok(code_addr)
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, callback);
        Ok(0)
    }
}

/// Frees an upcall stub allocated by [`register_upcall_stub`], releasing its executable trampoline
/// page and GC-rooted callback.
pub(crate) fn free_upcall_stub<V: VM + ?Sized>(vm: &V, code_addr: i64) -> bool {
    if code_addr == 0 {
        return false;
    }
    let Some(registry) = vm.resource_manager().get::<UpcallRegistry>() else {
        return false;
    };
    let removed = registry.stubs.lock().remove(&code_addr);
    if let Some(entry) = removed {
        UPCALL_DISPATCH_TABLE.write().remove(&entry.stub_id);
        return true;
    }
    false
}

/// Entry point invoked by [`upcall_trampoline`] from native C code.
#[cfg(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
extern "C" fn upcall_dispatch(stub_id: u64, frame: *mut UpcallFrame) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if frame.is_null() {
            return;
        }
        let callback = {
            let table = UPCALL_DISPATCH_TABLE.read();
            table.get(&stub_id).and_then(Weak::upgrade)
        };
        if let Some(callback) = callback {
            // SAFETY: `frame` was stack-allocated and populated by `ristretto_upcall_trampoline`.
            let frame_ref = unsafe { &mut *frame };
            callback(frame_ref);
        }
    }));
    if result.is_err() {
        tracing::error!("panic caught at FFM upcall boundary for stub {stub_id}");
    }
}

// ---------------------------------------------------------------------------
// Async Tokio bridge for running Java MethodHandles inside synchronous C upcalls
// ---------------------------------------------------------------------------

/// Runs an async future to completion from inside a synchronous `extern "C"` upcall callback,
/// supporting multi-thread Tokio workers, single-thread (`current_thread`) runtimes, and foreign
/// OS threads (`pthread_create`).
#[cfg(not(target_family = "wasm"))]
pub(crate) fn block_on_upcall<F, R>(stored_handle: Option<&tokio::runtime::Handle>, future: F) -> R
where
    F: Future<Output = R> + Send,
    R: Send,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
            tokio::task::block_in_place(|| handle.block_on(future))
        } else {
            // Single-threaded Tokio runtime cannot call `block_in_place`; run on a scoped
            // helper OS thread with a lightweight current-thread runtime.
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build();
                        match rt {
                            Ok(rt) => rt.block_on(future),
                            Err(_) => handle.block_on(future),
                        }
                    })
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
        }
    } else {
        // Foreign OS thread (e.g. pthread_create): use the VM's multi-thread Tokio runtime
        // handle if available, or spin up a lightweight local current-thread runtime.
        if let Some(handle) = stored_handle
            && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
        {
            return handle.block_on(future);
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        match rt {
            Ok(rt) => rt.block_on(future),
            Err(_) => {
                if let Some(handle) = stored_handle {
                    handle.block_on(future)
                } else {
                    std::process::abort()
                }
            }
        }
    }
}

/// Initializes a minimal `java/lang/Thread` object on a newly created foreign VM thread so
/// `Thread.currentThread()` returns a valid object during foreign-thread upcalls.
async fn attach_foreign_java_thread<T: Thread + 'static>(
    vm: &Arc<T::Vm>,
    thread: &Arc<T>,
    tid: u64,
) -> Result<()> {
    if thread.java_object().await.is_null() {
        let thread_class = thread.class("java/lang/Thread").await?;
        let mut java_thread = ristretto_classloader::Object::new(thread_class)?;
        let _ = java_thread.set_value("tid", Value::Long(tid.cast_signed()));
        let name =
            ristretto_types::JavaObject::to_object(&format!("ForeignUpcallThread-{tid}"), thread)
                .await?;
        let _ = java_thread.set_value("name", name);
        let java_thread_val = Value::from_object(vm.garbage_collector(), java_thread);
        thread.set_java_object(java_thread_val).await;
    }
    Ok(())
}

/// Invokes a Java `MethodHandle` from an upcall on either the active calling VM thread (for
/// same-thread re-entrant callbacks) or a freshly attached temporary VM thread (for foreign OS
/// threads such as `pthread_create`).
pub(crate) async fn invoke_upcall_method_handle<T: Thread + 'static>(
    vm: &Arc<T::Vm>,
    vm_key: usize,
    java_args: Vec<Value>,
) -> Result<Option<Value>> {
    if let Some(thread) = current_downcall_thread::<T>(vm_key) {
        return crate::java::lang::invoke::methodhandle::invoke(
            thread,
            ristretto_types::Parameters::new(java_args),
        )
        .await;
    }
    let tid = vm.next_thread_id()?;
    let thread = vm.create_thread(tid)?;
    let foreign_vm = thread.vm()?;
    attach_foreign_java_thread(&foreign_vm, &thread, tid).await?;
    crate::java::lang::invoke::methodhandle::invoke(
        thread,
        ristretto_types::Parameters::new(java_args),
    )
    .await
}

/// Invokes a static Java method from an upcall on either the active calling VM thread or a
/// freshly attached temporary VM thread.
pub(crate) async fn invoke_upcall_static<T: Thread + 'static>(
    vm: &Arc<T::Vm>,
    vm_key: usize,
    class_name: &str,
    method_signature: &str,
    args: &[Value],
) -> Result<Option<Value>> {
    if let Some(thread) = current_downcall_thread::<T>(vm_key) {
        return thread.invoke(class_name, method_signature, args).await;
    }
    let tid = vm.next_thread_id()?;
    let thread = vm.create_thread(tid)?;
    let foreign_vm = thread.vm()?;
    attach_foreign_java_thread(&foreign_vm, &thread, tid).await?;
    thread.invoke(class_name, method_signature, args).await
}

// ---------------------------------------------------------------------------
// High-level UpcallLinker callback builder (JDK 21 / 25)
// ---------------------------------------------------------------------------

/// Configuration describing an upcall stub to allocate for `UpcallLinker` or JDK 17
/// `ProgrammableUpcallHandler`.
pub(crate) struct UpcallStubSpec {
    pub(crate) target_mh: Value,
    pub(crate) target_type: MethodTypeDescriptor,
    pub(crate) arg_regs: Vec<VMStorageDescriptor>,
    pub(crate) ret_regs: Vec<VMStorageDescriptor>,
    pub(crate) shadow_space: usize,
    pub(crate) needs_return_buffer: bool,
    pub(crate) return_buffer_size: usize,
}

#[cfg(not(target_family = "wasm"))]
fn read_upcall_stack_word(caller_sp: *const u8, offset: usize, param_type: &str) -> u64 {
    if caller_sp.is_null() {
        return 0;
    }
    // SAFETY: `caller_sp` points to the native caller's outgoing stack argument area, valid for
    // the entire duration of the upcall, and `read_unaligned` handles arbitrary slot alignment.
    unsafe {
        let ptr = caller_sp.add(offset);
        match param_type {
            "boolean" | "byte" => u64::from(std::ptr::read_unaligned(ptr)),
            "short" | "char" => u64::from(std::ptr::read_unaligned(ptr.cast::<u16>())),
            "int" | "float" => u64::from(std::ptr::read_unaligned(ptr.cast::<u32>())),
            _ => std::ptr::read_unaligned(ptr.cast::<u64>()),
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn write_upcall_return_values(
    frame: &mut UpcallFrame,
    ret_regs: &[VMStorageDescriptor],
    return_type: &str,
    needs_return_buffer: bool,
    return_buf: &[u8],
    ret_opt: Option<Value>,
) {
    let (int_type, vec_type, _, _) = storage_classes_for_host();
    if needs_return_buffer {
        let mut buf_off = 0usize;
        for ret_reg in ret_regs {
            if ret_reg.storage_type == int_type {
                if let Some(slot) = map_out_gpr_slot(ret_reg.index_or_offset)
                    && let Some(gpr) = frame.gpr_out.get_mut(slot)
                    && let Some(slice) = return_buf.get(buf_off..buf_off + 8)
                    && let Ok(bytes) = <[u8; 8]>::try_from(slice)
                {
                    *gpr = u64::from_ne_bytes(bytes);
                }
                buf_off += 8;
            } else if ret_reg.storage_type == vec_type {
                if let Ok(idx) = usize::try_from(ret_reg.index_or_offset)
                    && let Some(vec_slot) = frame.vec_out.get_mut(idx)
                    && let Some(slice) = return_buf.get(buf_off..buf_off + 16)
                {
                    vec_slot.copy_from_slice(slice);
                }
                buf_off += 16;
            }
        }
    } else if let (Some(ret_reg), Some(ret_val)) = (ret_regs.first(), ret_opt) {
        if ret_reg.storage_type == int_type {
            if let (Some(slot), Ok(word)) = (
                map_out_gpr_slot(ret_reg.index_or_offset),
                encode_value_u64(&ret_val, return_type),
            ) && let Some(gpr) = frame.gpr_out.get_mut(slot)
            {
                *gpr = word;
            }
        } else if ret_reg.storage_type == vec_type
            && let (Ok(idx), Ok(vec16)) = (
                usize::try_from(ret_reg.index_or_offset),
                encode_value_vec16(&ret_val, return_type),
            )
            && let Some(vec_slot) = frame.vec_out.get_mut(idx)
        {
            *vec_slot = vec16;
        }
    }
}

/// Builds and registers an upcall stub for `UpcallLinker.makeUpcallStub`.
///
/// # Errors
///
/// Returns an error if the target handle's type or call-register descriptors are invalid.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "non-wasm targets perform fallible VM lookup and stub registration"
    )
)]
pub(crate) fn create_upcall_linker_stub<T: Thread + 'static>(
    caller_thread: &Arc<T>,
    spec: UpcallStubSpec,
) -> Result<i64> {
    if !FFM_SUPPORTED {
        return Ok(0);
    }

    #[cfg(not(target_family = "wasm"))]
    {
        let UpcallStubSpec {
            target_mh,
            target_type,
            arg_regs,
            ret_regs,
            shadow_space,
            needs_return_buffer,
            return_buffer_size,
        } = spec;
        let vm = caller_thread.vm()?;
        let vm_key = Arc::as_ptr(&vm).cast::<()>().addr();
        let vm_weak = Arc::downgrade(&vm);
        let stored_handle = tokio::runtime::Handle::try_current().ok();
        let (int_type, vec_type, stack_type, placeholder_type) = storage_classes_for_host();

        let callback: Arc<UpcallCallback> = Arc::new(move |frame: &mut UpcallFrame| {
            let Some(vm) = vm_weak.upgrade() else {
                return;
            };
            let mut return_buf = if needs_return_buffer {
                vec![0u8; return_buffer_size.max(16)]
            } else {
                Vec::new()
            };
            let ret_buf_addr = if needs_return_buffer {
                i64::try_from(return_buf.as_mut_ptr().expose_provenance()).unwrap_or(0)
            } else {
                0
            };

            let mut java_args = Vec::with_capacity(arg_regs.len() + 1);
            java_args.push(target_mh.clone());

            for (idx, storage) in arg_regs.iter().enumerate() {
                let param_type = target_type
                    .parameters
                    .get(idx)
                    .map_or("long", String::as_str);

                let arg_val = if storage.storage_type == placeholder_type {
                    match storage.index_or_offset {
                        stub_locations::RETURN_BUFFER => Ok(Some(Value::Long(ret_buf_addr))),
                        _ => Ok(Some(Value::Long(0))),
                    }
                } else if storage.storage_type == int_type {
                    if let Some(slot) = map_in_gpr_slot(storage.index_or_offset)
                        && let Some(&word) = frame.gpr_in.get(slot)
                    {
                        decode_value_from_u64(word, param_type)
                    } else {
                        Ok(Some(Value::Long(0)))
                    }
                } else if storage.storage_type == vec_type {
                    usize::try_from(storage.index_or_offset)
                        .ok()
                        .and_then(|reg_idx| frame.vec_in.get(reg_idx))
                        .map_or_else(
                            || Ok(Some(Value::Double(0.0))),
                            |reg| decode_value_from_vec16(reg, param_type),
                        )
                } else if storage.storage_type == stack_type {
                    let offset = usize::try_from(storage.index_or_offset).unwrap_or(0);
                    let word =
                        read_upcall_stack_word(frame.caller_sp, shadow_space + offset, param_type);
                    decode_value_from_u64(word, param_type)
                } else {
                    Ok(Some(Value::Long(0)))
                };

                match arg_val {
                    Ok(Some(v)) => java_args.push(v),
                    _ => java_args.push(Value::Long(0)),
                }
            }

            let invoke_result = block_on_upcall(stored_handle.as_ref(), async {
                invoke_upcall_method_handle::<T>(&vm, vm_key, java_args).await
            });

            match invoke_result {
                Ok(ret_opt) => {
                    write_upcall_return_values(
                        frame,
                        &ret_regs,
                        &target_type.return_type,
                        needs_return_buffer,
                        &return_buf,
                        ret_opt,
                    );
                }
                Err(error) => {
                    tracing::error!("FFM upcall invocation failed: {error}");
                }
            }
        });

        register_upcall_stub(vm.as_ref(), callback)
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (caller_thread, spec);
        Ok(0)
    }
}
