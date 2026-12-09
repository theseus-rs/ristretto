use super::exceptions::record_error;
use super::{FastVmContext, arc_owner_from_ptr, ctx_and_vm, guard_ffi, run_async_gc_safe};
use crate::Error::InternalError;
use crate::JavaError::NullPointerException;
use crate::JavaObject;
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::header::{LOCK_MASK, THIN_LOCK_BIT};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::FastJitContext;
use std::sync::atomic::Ordering;

/// Inflates the current thread's single active thin lock (if any) into `vm.monitor_registry()`
/// and `thread.explicit_monitors`, then publishes `INFLATED_LOCK_BIT` in `ObjectHeader::mark_word`.
///
/// Must be called before leaving JIT into `run_async_gc_safe`, before exiting `execute_fast`, and
/// before acquiring a second/static/inflated monitor on the same thread so `wait`/`notify`/
/// `holdsLock`/interpreter/contending threads always observe a consistent heavy monitor.
#[inline]
pub(super) fn inflate_current_thread_thin_lock(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
) {
    let raw_obj = jit_ctx.thin_lock_obj;
    if raw_obj == 0 {
        return;
    }
    inflate_current_thread_thin_lock_cold(jit_ctx, vm_ctx, raw_obj);
}

#[cold]
fn inflate_current_thread_thin_lock_cold(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    raw_obj: u64,
) {
    let depth = jit_ctx.thin_lock_depth.max(1);
    jit_ctx.thin_lock_obj = 0;
    jit_ctx.thin_lock_depth = 0;
    let ptr = raw_obj as usize as *mut ObjectHeader;
    let obj_gc = GcObject::from_live_header_rooted(vm_ctx.gc, ptr);
    if let Err(err) = vm_ctx
        .thread
        .acquire_inflated_monitor_for_thin_lock(&obj_gc, depth)
    {
        tracing::error!("failed to inflate active thin lock: {err}");
    }
    // Publish `INFLATED_LOCK_BIT` AFTER `monitor` is already owned `depth` times by this thread,
    // waking any contending thread spinning in `enter_monitor` to block cleanly on `Monitor`.
    obj_gc.mark_monitor_inflated();
}

/// Fast-path `monitorenter` / instance `ACC_SYNCHRONIZED` slow helper.
///
/// Retries uncontended thin-lock acquisition if the JIT CAS lost only to a concurrent GC header
/// update; otherwise inflates any active thin lock and falls back to synchronous
/// [`crate::Thread::try_enter_monitor`] and async [`crate::Thread::enter_monitor`].
pub(super) extern "C" fn jit_fast_monitorenter(ctx: *mut FastJitContext, bci: i32, obj: i64) {
    guard_ffi(
        ctx,
        "jit_fast_monitorenter",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let ptr = obj as usize as *mut ObjectHeader;
            if ptr.is_null() {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                return;
            }

            // If this thread's thin-lock slot is free, retry thin CAS while the header is still
            // unlocked (`00`) so a concurrent GC mark/age flip never forces unnecessary inflation.
            if jit_ctx.thin_lock_obj == 0 {
                // SAFETY: `ptr` is non-null and rooted by the caller's ShadowFrame.
                let mw = unsafe { &(*ptr).mark_word };
                let mut word = mw.load(Ordering::Acquire);
                while (word & LOCK_MASK) == 0 {
                    let desired = word | THIN_LOCK_BIT;
                    match mw.compare_exchange_weak(
                        word,
                        desired,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            jit_ctx.thin_lock_obj = ptr as usize as u64;
                            jit_ctx.thin_lock_depth = 1;
                            return;
                        }
                        Err(observed) => word = observed,
                    }
                }
            } else {
                // Nested lock (distinct object or depth overflow): inflate our active thin lock
                // first so both monitors live uniformly in `explicit_monitors`.
                inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
            }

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
            // Inflate any active thin lock first in case the caller previously thin-locked this
            // exact `Class` mirror (`synchronized(Foo.class)` -> `Foo.staticSync()`).
            inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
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
/// Handles contended (`11`) or GC-CAS-retry thin-lock exits directly in `mark_word`, and otherwise
/// completes synchronously via [`crate::Thread::exit_monitor`]. On `IllegalMonitorStateException`,
/// preserves any non-Java host unwind (`HOST_ERROR_SENTINEL`).
pub(super) extern "C" fn jit_fast_monitorexit(ctx: *mut FastJitContext, bci: i32, obj: i64) {
    guard_ffi(
        ctx,
        "jit_fast_monitorexit",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let ptr = obj as usize as *mut ObjectHeader;
            if ptr.is_null() {
                if jit_ctx.pending_exception != FastJitContext::HOST_ERROR_SENTINEL {
                    record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                }
                return;
            }

            // Thin-lock exit fallback (concurrent GC header update or contended `11` state):
            // clear `LOCK_MASK` (`01|11 -> 00`) with Release ordering so any waiting thread can
            // immediately transition `00 -> 10` and acquire the heavy monitor.
            if jit_ctx.thin_lock_obj == ptr as usize as u64 {
                if jit_ctx.thin_lock_depth > 1 {
                    jit_ctx.thin_lock_depth -= 1;
                    return;
                }
                jit_ctx.thin_lock_obj = 0;
                jit_ctx.thin_lock_depth = 0;
                // SAFETY: `ptr` is non-null and rooted while we release its thin lock.
                let mw = unsafe { &(*ptr).mark_word };
                let mut word = mw.load(Ordering::Relaxed);
                loop {
                    let unlocked = word & !LOCK_MASK;
                    match mw.compare_exchange_weak(
                        word,
                        unlocked,
                        Ordering::Release,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => return,
                        Err(observed) => word = observed,
                    }
                }
            }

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

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Object;
    use ristretto_types::Thread as _;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn jit_fast_monitor_helpers_cover_thin_lock_npe_and_exit_paths() -> crate::Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let gc_ctx = thread.gc_context().expect("gc context");
        let obj_class = thread.class("java/lang/Object").await?;
        let val1 = Value::from_object(gc, Object::new(obj_class.clone())?);
        let val2 = Value::from_object(gc, Object::new(obj_class)?);
        let Value::Object(Some(obj1)) = &val1 else {
            return Err(InternalError("expected object 1".to_owned()));
        };
        let Value::Object(Some(obj2)) = &val2 else {
            return Err(InternalError("expected object 2".to_owned()));
        };
        let raw1 = obj1.header_ptr() as usize as i64;
        let raw2 = obj2.header_ptr() as usize as i64;

        let mut vm_ctx = FastVmContext {
            gc,
            gc_ctx,
            vm: &vm,
            thread: &thread,
            entry_shadow_frame_top: std::ptr::null(),
            pending_exception_root: None,
            pending_host_error: None,
        };
        let mut jit_ctx = FastJitContext {
            tlab_cursor: std::ptr::null_mut(),
            tlab_limit: std::ptr::null_mut(),
            tlab_span_start: std::ptr::null_mut(),
            alloc_mark_word: 0,
            local_alloc_objects: 0,
            safepoint_flag: std::ptr::null(),
            satb_active: std::ptr::null(),
            card_table_bias: std::ptr::null_mut(),
            arena_base: 0,
            arena_len: 0,
            shadow_frame_top: std::ptr::null(),
            pending_exception: 0,
            vm_ctx: (&raw mut vm_ctx).cast::<u8>(),
            object_array_type_id: 0,
            call_depth: 0,
            vector_tids: std::ptr::from_ref(vm.vector_type_ids()),
            thin_lock_obj: 0,
            thin_lock_depth: 0,
            thin_lock_pad: 0,
        };
        let ctx_ptr: *mut FastJitContext = &raw mut jit_ctx;

        // 1. Null object on monitorenter sets NPE.
        jit_fast_monitorenter(ctx_ptr, 0, 0);
        assert_ne!(jit_ctx.pending_exception, 0);
        jit_ctx.pending_exception = 0;
        vm_ctx.pending_exception_root = None;

        // 2. Uncontended thin lock acquire via helper CAS loop.
        jit_fast_monitorenter(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_obj, raw1 as u64);
        assert_eq!(jit_ctx.thin_lock_depth, 1);

        // 3. Re-entrant depth decrement in monitorexit helper.
        jit_ctx.thin_lock_depth = 2;
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_depth, 1);
        assert_eq!(jit_ctx.thin_lock_obj, raw1 as u64);

        // 4. Final thin lock release via helper CAS loop.
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_obj, 0);
        assert_eq!(jit_ctx.thin_lock_depth, 0);

        // 5. Null object on monitorexit sets NPE.
        jit_fast_monitorexit(ctx_ptr, 0, 0);
        assert_ne!(jit_ctx.pending_exception, 0);
        jit_ctx.pending_exception = 0;
        vm_ctx.pending_exception_root = None;

        // 6. Exiting unowned monitor records IllegalMonitorStateException.
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_ne!(jit_ctx.pending_exception, 0);
        jit_ctx.pending_exception = 0;
        vm_ctx.pending_exception_root = None;

        // 7. Nested enter on a second object inflates active thin lock and acquires second monitor.
        jit_fast_monitorenter(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_obj, raw1 as u64);
        jit_fast_monitorenter(ctx_ptr, 0, raw2);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_obj, 0);
        jit_fast_monitorexit(ctx_ptr, 0, raw2);
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.pending_exception, 0);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn raw_and_pinned_monitors_inflate_header_against_thin_locks() -> crate::Result<()> {
        use ristretto_gc::header::{INFLATED_LOCK_BIT, THIN_CONTENDED_BITS};
        use ristretto_types::VM as _;

        let (vm, thread_a) = crate::test::thread().await?;
        let thread_b = vm.create_thread(vm.next_thread_id()?)?;
        let gc = vm.garbage_collector();
        let obj_class = thread_a.class("java/lang/Object").await?;

        // 1. `try_enter_monitor_raw` on an unlocked object inflates `mark_word` (`00 -> 10`) so
        //    a contending JIT thread cannot acquire a thin lock simultaneously.
        let val_raw = Value::from_object(gc, Object::new(obj_class.clone())?);
        let Value::Object(Some(obj_raw)) = &val_raw else {
            return Err(InternalError("expected raw object".to_owned()));
        };
        assert!(thread_a.try_enter_monitor_raw(&vm, gc, obj_raw.heap_ref())?);
        // SAFETY: `obj_raw` is rooted for the duration of this test.
        let lock_bits =
            unsafe { (*obj_raw.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(lock_bits, INFLATED_LOCK_BIT);
        assert!(!thread_b.try_enter_monitor(obj_raw)?);
        thread_a.exit_monitor_raw(&vm, gc, obj_raw.heap_ref())?;

        // 2. When another thread holds a thin lock (`01`), `try_enter_monitor_raw` marks it
        //    contended (`11`) and returns `Ok(false)` (both on `01 -> 11` and subsequent `11`),
        //    and `inflate_monitor_async` waits across yields + sleep until the thin lock clears.
        let val_thin = Value::from_object(gc, Object::new(obj_class.clone())?);
        let Value::Object(Some(obj_thin)) = &val_thin else {
            return Err(InternalError("expected thin object".to_owned()));
        };
        // SAFETY: `obj_thin` is rooted; simulate active thin lock (`01`).
        unsafe {
            (*obj_thin.header_ptr())
                .mark_word
                .fetch_or(THIN_LOCK_BIT, Ordering::AcqRel);
        }
        assert!(!thread_b.try_enter_monitor_raw(&vm, gc, obj_thin.heap_ref())?);
        // SAFETY: `obj_thin` is rooted.
        let contended_bits =
            unsafe { (*obj_thin.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(contended_bits, THIN_CONTENDED_BITS);
        // Second call hits the already-contended (`11`) branch.
        assert!(!thread_b.try_enter_monitor_raw(&vm, gc, obj_thin.heap_ref())?);

        let releaser_obj = obj_thin.rooted_clone();
        let releaser = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            // SAFETY: `releaser_obj` keeps the header rooted; release contended thin lock (`11 -> 00`).
            let mw = unsafe { &(*releaser_obj.header_ptr()).mark_word };
            let mut word = mw.load(Ordering::Relaxed);
            loop {
                let unlocked = word & !LOCK_MASK;
                match mw.compare_exchange_weak(word, unlocked, Ordering::Release, Ordering::Relaxed)
                {
                    Ok(_) => break,
                    Err(observed) => word = observed,
                }
            }
        });
        obj_thin.inflate_monitor_async().await;
        releaser
            .await
            .map_err(|err| InternalError(err.to_string()))?;
        // SAFETY: `obj_thin` is rooted.
        let inflated_bits =
            unsafe { (*obj_thin.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(inflated_bits, INFLATED_LOCK_BIT);

        // 3. `enter_monitor_pinned` inflates an unlocked object before acquiring the heavy monitor.
        let val_pinned = Value::from_object(gc, Object::new(obj_class)?);
        let Value::Object(Some(obj_pinned)) = &val_pinned else {
            return Err(InternalError("expected pinned object".to_owned()));
        };
        thread_a.enter_monitor_pinned(obj_pinned).await?;
        // SAFETY: `obj_pinned` is rooted.
        let pinned_bits =
            unsafe { (*obj_pinned.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(pinned_bits, INFLATED_LOCK_BIT);
        thread_a.exit_monitor(obj_pinned)?;
        Ok(())
    }
}
