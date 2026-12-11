use super::exceptions::record_error;
use super::monitor::inflate_current_thread_thin_lock;
use super::{ctx_and_vm, encode_opt_value, guard_ffi, run_async_gc_safe, tlab_sync_in};
use crate::intrinsic_methods::IntrinsicMethod;
use ristretto_classfile::FieldType;
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::{FastJitContext, FastShadowFrame, FastValueKind};
use ristretto_types::Parameters;

/// Pinned descriptor for a Fast-JIT sync-intrinsic trampoline, retained inside the trampoline's
/// `FastIcTable` for as long as the compiled `FastFunction` remains reachable.
#[derive(Debug)]
pub(crate) struct SyncIntrinsicDesc {
    pub(crate) intrinsic: IntrinsicMethod,
    pub(crate) arg_kinds: Box<[FastValueKind]>,
    pub(crate) ret_type: Option<FieldType>,
}

/// Unified C-ABI runtime bridge for all compiled Fast-JIT sync-intrinsic trampolines.
///
/// Invokes any [`IntrinsicMethod::Sync`] or [`IntrinsicMethod::FastSync`] directly on the attached
/// mutator thread without entering `run_async_gc_safe`, `block_in_place`, `FastStackSyncGuard`, or
/// locking `slot.tlab` on the non-allocating fast path, while lazily flushing JIT TLAB state on
/// demand if an intrinsic allocates or triggers GC and preserving exact Java exception stack traces
/// via `record_error`.
pub(super) extern "C" fn jit_fast_call_sync_intrinsic(
    ctx: *mut FastJitContext,
    desc_ptr: *const u8,
    args_ptr: *const u64,
) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_call_sync_intrinsic",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            // SAFETY: `desc_ptr` points to an `Arc<SyncIntrinsicDesc>` pinned by the trampoline's `FastIcTable`.
            let desc = unsafe { &*desc_ptr.cast::<SyncIntrinsicDesc>() };

            // Inflate any active thin lock on this thread before running an arbitrary sync
            // intrinsic (e.g. `Object.notify`, `Object.notifyAll`, `Thread.holdsLock`) so monitor
            // registry queries observe consistent ownership. Single non-taken branch when unlocked.
            if jit_ctx.thin_lock_obj != 0 {
                inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
            }

            let mut params = Parameters::default();
            if !desc.arg_kinds.is_empty() {
                // SAFETY: trampoline passes a valid contiguous buffer of `desc.arg_kinds.len()`
                // raw 64-bit JVM argument cells.
                let raw_args =
                    unsafe { std::slice::from_raw_parts(args_ptr, desc.arg_kinds.len()) };
                for (&kind, &raw) in desc.arg_kinds.iter().zip(raw_args) {
                    let val = match kind {
                        FastValueKind::Int => Value::Int(raw as i32),
                        FastValueKind::Long => Value::Long(raw as i64),
                        FastValueKind::Float => Value::Float(f32::from_bits(raw as u32)),
                        FastValueKind::Double => Value::Double(f64::from_bits(raw)),
                        FastValueKind::Object => {
                            let ptr = raw as usize as *mut ObjectHeader;
                            Value::Object(GcObject::from_heap_ref_rooted(vm_ctx.gc, HeapRef(ptr)))
                        }
                        FastValueKind::Void => continue,
                    };
                    params.push(val);
                }
            }

            let (sync_outcome, tlab_mutated) = vm_ctx.gc_ctx.with_lazy_jit_tlab_flush(
                jit_ctx.tlab_cursor,
                jit_ctx.tlab_span_start,
                jit_ctx.local_alloc_objects,
                jit_ctx.shadow_frame_top.cast(),
                || match desc.intrinsic {
                    IntrinsicMethod::Sync(func) => {
                        SyncOutcome::Done(func(vm_ctx.thread.clone(), params))
                    }
                    IntrinsicMethod::FastSync {
                        try_sync,
                        async_fallback,
                    } => match try_sync(vm_ctx.thread, &params) {
                        Ok(Some(val)) => SyncOutcome::Done(Ok(val)),
                        Ok(None) => SyncOutcome::Fallback(async_fallback, params),
                        Err(err) => SyncOutcome::Done(Err(err)),
                    },
                    IntrinsicMethod::Async(func) => SyncOutcome::Fallback(func, params),
                },
            );

            if tlab_mutated || vm_ctx.gc.current_alloc_mark_word() != jit_ctx.alloc_mark_word {
                tlab_sync_in(jit_ctx, vm_ctx);
            }

            let result = match sync_outcome {
                SyncOutcome::Done(res) => res,
                SyncOutcome::Fallback(async_fn, fallback_params) => {
                    let thread = vm_ctx.thread.clone();
                    run_async_gc_safe(jit_ctx, vm_ctx, async move {
                        async_fn(thread, fallback_params).await
                    })
                }
            };

            match result {
                Ok(opt_val) => encode_opt_value(opt_val, desc.ret_type.as_ref()) as i64,
                Err(err) => {
                    let bci = if jit_ctx.shadow_frame_top.is_null() {
                        0
                    } else {
                        // SAFETY: `shadow_frame_top` points to the caller's live `FastShadowFrame`.
                        unsafe {
                            (*jit_ctx.shadow_frame_top.cast::<FastShadowFrame>()).current_bci as i32
                        }
                    };
                    record_error(jit_ctx, vm_ctx, bci, err);
                    0
                }
            }
        }),
    )
}

enum SyncOutcome {
    Done(crate::Result<Option<Value>>),
    Fallback(
        ristretto_types::AsyncIntrinsicMethod<crate::Thread>,
        Parameters,
    ),
}
