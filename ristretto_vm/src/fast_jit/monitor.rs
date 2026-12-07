use super::exceptions::record_error;
use super::{arc_owner_from_ptr, ctx_and_vm, guard_ffi, run_async_gc_safe};
use crate::Error::InternalError;
use crate::JavaError::NullPointerException;
use crate::JavaObject;
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::FastJitContext;

/// Fast-path `monitorenter` / instance `ACC_SYNCHRONIZED` helper.
///
/// Uncontended and re-entrant monitor acquisitions complete synchronously via
/// [`crate::Thread::try_enter_monitor`] without detaching from GC or touching Tokio; only
/// contended monitors fall back to [`run_async_gc_safe`] so blocked threads never stall GC.
pub(super) extern "C" fn jit_fast_monitorenter(ctx: *mut FastJitContext, bci: i32, obj: i64) {
    guard_ffi(
        ctx,
        "jit_fast_monitorenter",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let ptr = obj as usize as *mut ObjectHeader;
            let Some(obj_gc) = GcObject::from_heap_ref_rooted(vm_ctx.gc, HeapRef(ptr)) else {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                return;
            };
            match vm_ctx.thread.try_enter_monitor(&obj_gc) {
                Ok(true) => {}
                Ok(false) => {
                    let thread = vm_ctx.thread.clone();
                    let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                        thread.enter_monitor(&obj_gc).await
                    });
                    if let Err(err) = res {
                        record_error(jit_ctx, vm_ctx, bci, err);
                    }
                }
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, bci, err);
                }
            }
        }),
    );
}

/// Fast-path static `ACC_SYNCHRONIZED` entry helper: acquires the declaring class's
/// `java.lang.Class` mirror monitor and returns the mirror's raw `ObjectHeader` pointer so the
/// compiled function can root it in its `ShadowFrame` and release it in its epilogue.
pub(super) extern "C" fn jit_fast_monitorenter_static(
    ctx: *mut FastJitContext,
    class_ptr: *const u8,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_monitorenter_static",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by `FastIcTable`.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let class = owner.class.clone();

            // Fast synchronous path: class mirror already allocated and monitor uncontended.
            if let Ok(Some(Value::Object(Some(mirror)))) = class.object() {
                match vm_ctx.thread.try_enter_monitor(&mirror) {
                    Ok(true) => return mirror.header_ptr() as usize as i64,
                    Ok(false) => {
                        let ptr = mirror.header_ptr() as usize as i64;
                        let thread = vm_ctx.thread.clone();
                        let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                            thread.enter_monitor(&mirror).await
                        });
                        return match res {
                            Ok(()) => ptr,
                            Err(err) => {
                                record_error(jit_ctx, vm_ctx, 0, err);
                                0
                            }
                        };
                    }
                    Err(err) => {
                        record_error(jit_ctx, vm_ctx, 0, err);
                        return 0;
                    }
                }
            }

            // Slow path: lazily materialize the `java.lang.Class` mirror and acquire its monitor.
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let mirror = class.to_object(&thread).await?;
                let Value::Object(Some(reference)) = mirror else {
                    return Err(InternalError(
                        "Invalid synchronized class mirror".to_owned(),
                    ));
                };
                let ptr = reference.header_ptr() as usize as i64;
                thread.enter_monitor(&reference).await?;
                Ok(ptr)
            });
            match res {
                Ok(ptr) => ptr,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, 0, err);
                    0
                }
            }
        }),
    )
}

/// Fast-path `monitorexit` / `ACC_SYNCHRONIZED` exit helper.
///
/// Always completes synchronously via [`crate::Thread::exit_monitor`]. On
/// `IllegalMonitorStateException`, preserves any non-Java host unwind (`HOST_ERROR_SENTINEL`).
pub(super) extern "C" fn jit_fast_monitorexit(ctx: *mut FastJitContext, bci: i32, obj: i64) {
    guard_ffi(
        ctx,
        "jit_fast_monitorexit",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let ptr = obj as usize as *mut ObjectHeader;
            let Some(obj_gc) = GcObject::from_heap_ref_rooted(vm_ctx.gc, HeapRef(ptr)) else {
                if jit_ctx.pending_exception != FastJitContext::HOST_ERROR_SENTINEL {
                    record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                }
                return;
            };
            if let Err(err) = vm_ctx.thread.exit_monitor(&obj_gc)
                && jit_ctx.pending_exception != FastJitContext::HOST_ERROR_SENTINEL
            {
                record_error(jit_ctx, vm_ctx, bci, err);
            }
        }),
    );
}
