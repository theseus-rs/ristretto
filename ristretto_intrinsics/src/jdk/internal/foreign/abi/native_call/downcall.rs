#![cfg_attr(
    all(
        not(target_family = "wasm"),
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ),
    expect(
        unsafe_code,
        reason = "FFM native downcall invokes C function pointers and reads thread-local errno/GetLastError"
    )
)]

#[cfg(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
use super::trampoline::downcall_trampoline;
use super::{
    DowncallFrame, capture_mask, decode_value_from_u64, decode_value_from_vec16, encode_value_u64,
    encode_value_vec16, map_in_gpr_slot, map_out_gpr_slot, resolve_heap_or_native_address,
    storage_classes_for_host, stub_locations,
};
use crate::foreign_memory;
use crate::jdk::internal::foreign::abi::nativeentrypoint::DowncallStub;
use crate::native_library::FFM_SUPPORTED;
use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::{JavaError, NativeMemory, Result, Thread, VM};
use std::any::Any;
use std::cell::RefCell;
use std::sync::Arc;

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

/// Invokes a prepared [`DowncallFrame`] through the native assembly trampoline.
///
/// Handles GC safepoint detachment, active-thread TLS registration for re-entrant upcalls, and
/// immediate capture of thread-local OS error state.
///
/// # Errors
///
/// Returns `UnsupportedOperationException` on targets without native FFM support.
pub fn invoke_raw_downcall<T: Thread + 'static>(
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
            let offset = shadow_space
                .checked_add(offset)
                .ok_or_else(|| InternalError("downcall stack offset overflow".to_string()))?;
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
            let slot_end = offset
                .checked_add(slot_size)
                .ok_or_else(|| InternalError("downcall stack frame size overflow".to_string()))?;
            max_stack_end = max_stack_end.max(slot_end);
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

    let aligned_stack_len = max_stack_end
        .checked_next_multiple_of(16)
        .ok_or_else(|| InternalError("downcall aligned stack length overflow".to_string()))?;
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
