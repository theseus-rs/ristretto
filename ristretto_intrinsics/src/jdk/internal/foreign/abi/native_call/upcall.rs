#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "FFM upcall dispatch dereferences trampoline frame pointers and reads native caller stack arguments"
    )
)]

use super::UpcallFrame;
use super::downcall::current_downcall_thread;
#[cfg(not(target_family = "wasm"))]
use super::trampoline::ExecutableTrampoline;
#[cfg(not(target_family = "wasm"))]
use super::{
    decode_value_from_u64, decode_value_from_vec16, encode_value_u64, encode_value_vec16,
    map_in_gpr_slot, map_out_gpr_slot, storage_classes_for_host, stub_locations,
};
use crate::jdk::internal::foreign::abi::nativeentrypoint::{
    MethodTypeDescriptor, VMStorageDescriptor,
};
use crate::native_library::FFM_SUPPORTED;
use ristretto_classloader::Value;
use ristretto_types::{Result, Thread, VM};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};

// ---------------------------------------------------------------------------
// Per-VM UpcallRegistry & native upcall dispatch
// ---------------------------------------------------------------------------

/// Type-erased callback invoked from `upcall_dispatch`.
pub(crate) type UpcallCallback = dyn Fn(&mut UpcallFrame) + Send + Sync;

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

/// Entry point invoked by [`super::trampoline::upcall_trampoline`] from native C code.
#[cfg(all(
    not(target_family = "wasm"),
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
pub(super) extern "C" fn upcall_dispatch(stub_id: u64, frame: *mut UpcallFrame) {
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

/// Runs an async future to completion from inside a synchronous `extern "C"` upcall callback.
///
/// Supports multi-thread Tokio workers, single-thread (`current_thread`) runtimes, and foreign OS
/// threads (`pthread_create`).
#[cfg(not(target_family = "wasm"))]
pub fn block_on_upcall<F, R>(stored_handle: Option<&tokio::runtime::Handle>, future: F) -> R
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
        let java_thread_val =
            Value::try_from_object_async(vm.garbage_collector(), java_thread).await?;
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
pub(super) fn read_upcall_stack_word(caller_sp: *const u8, offset: usize, param_type: &str) -> u64 {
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
pub(crate) fn write_upcall_return_values(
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
                let Some(next_off) = buf_off.checked_add(8) else {
                    break;
                };
                if let Some(slot) = map_out_gpr_slot(ret_reg.index_or_offset)
                    && let Some(gpr) = frame.gpr_out.get_mut(slot)
                    && let Some(slice) = return_buf.get(buf_off..next_off)
                    && let Ok(bytes) = <[u8; 8]>::try_from(slice)
                {
                    *gpr = u64::from_ne_bytes(bytes);
                }
                buf_off = next_off;
            } else if ret_reg.storage_type == vec_type {
                let Some(next_off) = buf_off.checked_add(16) else {
                    break;
                };
                if let Ok(idx) = usize::try_from(ret_reg.index_or_offset)
                    && let Some(vec_slot) = frame.vec_out.get_mut(idx)
                    && let Some(slice) = return_buf.get(buf_off..next_off)
                {
                    vec_slot.copy_from_slice(slice);
                }
                buf_off = next_off;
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
