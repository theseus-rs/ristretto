use super::exceptions::record_error;
use super::{
    FastVmContext, arc_owner_from_ptr, ctx_and_vm, guard_ffi, run_async_gc_safe_coop,
    run_async_gc_safe_coop_prologue,
};
use crate::Error::InternalError;
use crate::JavaError::NullPointerException;
use crate::JavaObject;
use ristretto_classloader::{GcObject, Value};
#[cfg(not(target_family = "wasm"))]
use ristretto_gc::header::THIN_CONTENDED_BITS;
use ristretto_gc::header::{
    BIAS_CHECK_MASK, BIAS_OWNER_MASK, INFLATED_LOCK_BIT, LOCK_MASK, THIN_LOCK_BIT,
};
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

/// Inflates all active thin/biased locks held by the current thread if any of them has been
/// marked contended (`THIN_CONTENDED_BITS`) by another thread or bias revoker before acknowledging
/// a safepoint handshake.
#[cfg(not(target_family = "wasm"))]
#[inline]
pub(super) fn inflate_contended_thin_locks(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
) {
    let top_obj = jit_ctx.thin_lock_obj;
    if top_obj == 0 {
        return;
    }
    let is_contended = |raw: u64| -> bool {
        if raw == 0 {
            return false;
        }
        let ptr = raw as usize as *const ObjectHeader;
        // SAFETY: `raw` is a live thin/biased lock currently held by this thread.
        let word = unsafe { (&*ptr).mark_word.load(Ordering::Acquire) };
        (word & LOCK_MASK) == THIN_CONTENDED_BITS
    };
    let mut any_contended = is_contended(top_obj);
    if !any_contended {
        let prev_len =
            (jit_ctx.thin_lock_prev_len as usize).min(FastJitContext::THIN_LOCK_PREV_SLOTS);
        for i in 0..prev_len {
            if jit_ctx
                .thin_lock_prev_objs
                .get(i)
                .copied()
                .is_some_and(is_contended)
            {
                any_contended = true;
                break;
            }
        }
    }
    if any_contended {
        inflate_current_thread_thin_lock_cold(jit_ctx, vm_ctx, top_obj);
    }
}

/// Thread-local safepoint hook callback registered by `execute_fast` / `execute_fast_osr` so any
/// GC or fence handshake (even one reached through TLAB slow-path refill or a Rust intrinsic)
/// inflates contended thin/biased locks before acknowledging `fence_epoch`.
#[cfg(not(target_family = "wasm"))]
pub(super) fn safepoint_inflate_contended_hook(ctx: *mut ()) {
    let ctx_ptr = ctx.cast::<FastJitContext>();
    // SAFETY: `SafepointHookGuard` is popped before `jit_ctx` leaves `execute_fast`/`execute_fast_osr`
    // and suspended whenever an enclosing FFI helper holds `&mut FastJitContext` across a nested call.
    let jit_ctx = unsafe { &mut *ctx_ptr };
    if jit_ctx.thin_lock_obj == 0 {
        return;
    }
    // SAFETY: `vm_ctx` outlives `jit_ctx` on the stack of `execute_fast`/`execute_fast_osr`.
    let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
    inflate_contended_thin_locks(jit_ctx, vm_ctx);
}

/// Thread-local pre-detach hook callback registered by `execute_fast` / `execute_fast_osr` so
/// `detach_while` / `detach_current_mutator_while` always inflates all active thin/biased locks
/// before exposing this thread's `MutatorSlot` as `MUTATOR_DETACHED`.
#[cfg(not(target_family = "wasm"))]
pub(super) fn detach_inflate_all_hook(ctx: *mut ()) {
    let ctx_ptr = ctx.cast::<FastJitContext>();
    // SAFETY: `SafepointHookGuard` is popped before `jit_ctx` leaves `execute_fast`/`execute_fast_osr`
    // and suspended whenever an enclosing FFI helper holds `&mut FastJitContext` across a nested call.
    let jit_ctx = unsafe { &mut *ctx_ptr };
    if jit_ctx.thin_lock_obj == 0 {
        return;
    }
    // SAFETY: `vm_ctx` outlives `jit_ctx` on the stack of `execute_fast`/`execute_fast_osr`.
    let vm_ctx = unsafe { &*jit_ctx.vm_ctx.cast::<FastVmContext<'_>>() };
    inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
}

#[cold]
fn inflate_single_thin_lock(vm_ctx: &FastVmContext<'_>, raw_obj: u64, depth: u32) {
    let ptr = raw_obj as usize as *mut ObjectHeader;
    let obj_gc = GcObject::from_live_header_rooted(vm_ctx.gc, ptr);
    // Clear any unhashed biased-lock owner ID before requesting `get_monitor_id` (which initializes
    // `HASH_BIT | ObjectId` in bits 16..63) while keeping `LOCK_MASK` (`01`/`11`) held.
    obj_gc.clear_monitor_bias();
    match vm_ctx
        .thread
        .acquire_inflated_monitor_for_thin_lock(&obj_gc, depth.max(1))
    {
        Ok(()) => {
            // Publish `INFLATED_LOCK_BIT` AFTER `monitor` is already owned `depth` times by this
            // thread, waking any contending thread spinning in `enter_monitor` to block cleanly on
            // `Monitor`.
            obj_gc.mark_monitor_inflated();
        }
        Err(err) => {
            tracing::error!("failed to inflate active thin lock: {err}");
        }
    }
}

#[cold]
fn inflate_current_thread_thin_lock_cold(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    top_obj: u64,
) {
    let prev_len = (jit_ctx.thin_lock_prev_len as usize).min(FastJitContext::THIN_LOCK_PREV_SLOTS);
    let prev_objs = jit_ctx.thin_lock_prev_objs;
    let prev_depths = jit_ctx.thin_lock_prev_depths;
    let top_depth = jit_ctx.thin_lock_depth.max(1);

    jit_ctx.thin_lock_obj = 0;
    jit_ctx.thin_lock_depth = 0;
    jit_ctx.thin_lock_prev_len = 0;

    // Inflate bottom-to-top so `thread.explicit_monitors` matches exact lock acquisition order.
    for i in 0..prev_len {
        if let (Some(&raw), Some(&depth)) = (prev_objs.get(i), prev_depths.get(i))
            && raw != 0
        {
            inflate_single_thin_lock(vm_ctx, raw, depth);
        }
    }
    inflate_single_thin_lock(vm_ctx, top_obj, top_depth);
}

/// Releases a thin/biased lock header, returning `true` if released cleanly or `false` if the
/// header was already inflated (`INFLATED_LOCK_BIT`) so the caller must exit via `exit_monitor_raw`.
/// Never clears `INFLATED_LOCK_BIT` (preserving monitor inflation monotonicity).
#[inline]
fn release_thin_lock_header(ptr: *mut ObjectHeader, bias_mark_pattern: u64) -> bool {
    // SAFETY: `ptr` is non-null and rooted while we release its thin/biased lock.
    let mw = unsafe { &(*ptr).mark_word };
    let mut word = mw.load(Ordering::Acquire);
    // Still uncontended biased to the owning thread: keep bias bits intact with zero atomic writes.
    if bias_mark_pattern != 0 && (word & BIAS_CHECK_MASK) == bias_mark_pattern {
        return true;
    }
    loop {
        match word & LOCK_MASK {
            INFLATED_LOCK_BIT => return false,
            0 => return true,
            _ => {}
        }
        let unlocked = word & !(LOCK_MASK | BIAS_OWNER_MASK);
        match mw.compare_exchange_weak(word, unlocked, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(observed) => word = observed,
        }
    }
}

#[inline]
fn push_thin_lock_entry(jit_ctx: &mut FastJitContext, prev_len: usize, raw_u64: u64) {
    if jit_ctx.thin_lock_obj != 0
        && let (Some(o_slot), Some(d_slot)) = (
            jit_ctx.thin_lock_prev_objs.get_mut(prev_len),
            jit_ctx.thin_lock_prev_depths.get_mut(prev_len),
        )
    {
        *o_slot = jit_ctx.thin_lock_obj;
        *d_slot = jit_ctx.thin_lock_depth;
        jit_ctx.thin_lock_prev_len = u32::try_from(prev_len + 1).unwrap_or(0);
    }
    jit_ctx.thin_lock_obj = raw_u64;
    jit_ctx.thin_lock_depth = 1;
}

/// Attempts uncontended biased or thin lock acquisition on `ptr` into `jit_ctx`'s local stack.
///
/// # Safety
/// `ptr` must be non-null and rooted by the caller's `FastShadowFrame`.
unsafe fn try_acquire_thin_or_biased(
    jit_ctx: &mut FastJitContext,
    ptr: *mut ObjectHeader,
    raw_u64: u64,
    prev_len: usize,
) -> bool {
    if jit_ctx.thin_lock_obj != 0 && prev_len >= FastJitContext::THIN_LOCK_PREV_SLOTS {
        return false;
    }
    // SAFETY: caller guarantees `ptr` is non-null and rooted by the active `FastShadowFrame`.
    let mw = unsafe { &(*ptr).mark_word };
    let bias_pat = jit_ctx.bias_mark_pattern;
    let mut word = mw.load(Ordering::Acquire);
    if bias_pat != 0 && (word & BIAS_CHECK_MASK) == bias_pat {
        push_thin_lock_entry(jit_ctx, prev_len, raw_u64);
        return true;
    }
    while (word & LOCK_MASK) == 0 {
        let acquire_bits = if bias_pat != 0 && (word & BIAS_OWNER_MASK) == 0 {
            bias_pat
        } else {
            THIN_LOCK_BIT
        };
        let desired = word | acquire_bits;
        match mw.compare_exchange_weak(word, desired, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => {
                push_thin_lock_entry(jit_ctx, prev_len, raw_u64);
                return true;
            }
            Err(observed) => word = observed,
        }
    }
    false
}

/// Fast-path `monitorenter` / instance `ACC_SYNCHRONIZED` slow helper.
///
/// Handles re-entrant acquisition on outer thin-locked objects (`A -> B -> A`), retries uncontended
/// thin-lock acquisition if the JIT CAS lost only to a concurrent GC header update, pushes nested
/// locks onto the 8-slot thread-local thin-lock stack without inflation, and otherwise falls back
/// to zero-rooting [`crate::Thread::try_enter_monitor_raw`] and async [`crate::Thread::enter_monitor`].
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
            let raw_u64 = ptr as usize as u64;

            // 1. Re-entrant acquisition on top-of-stack or any outer thin-locked object (`A->B->A`).
            if jit_ctx.thin_lock_obj == raw_u64
                && let Some(next_depth) = jit_ctx.thin_lock_depth.checked_add(1)
            {
                jit_ctx.thin_lock_depth = next_depth;
                return;
            }
            let prev_len =
                (jit_ctx.thin_lock_prev_len as usize).min(FastJitContext::THIN_LOCK_PREV_SLOTS);
            for i in 0..prev_len {
                if jit_ctx.thin_lock_prev_objs.get(i).copied() == Some(raw_u64)
                    && let Some(depth_slot) = jit_ctx.thin_lock_prev_depths.get_mut(i)
                    && let Some(next_depth) = depth_slot.checked_add(1)
                {
                    *depth_slot = next_depth;
                    return;
                }
            }

            // 2. If the thread-local thin-lock stack has room, accept an already-biased-to-us
            //    header with zero CAS, or retry uncontended bias/thin CAS while unlocked (`00`)
            //    so concurrent GC mark/age updates or nested distinct locks never force inflation.
            // SAFETY: `ptr` is non-null and rooted by the caller's ShadowFrame.
            if unsafe { try_acquire_thin_or_biased(jit_ctx, ptr, raw_u64, prev_len) } {
                return;
            }

            // 3. Inflated/contended monitor or >8 nested distinct locks: inflate any active thin
            //    locks so all monitors live uniformly in `explicit_monitors`, then use the
            //    zero-rooting raw fast path before falling back to async blocking.
            inflate_current_thread_thin_lock(jit_ctx, vm_ctx);

            let try_enter_res = {
                #[cfg(not(target_family = "wasm"))]
                let _suspend_hooks = ristretto_gc::handshake::SafepointHookGuard::suspend();
                vm_ctx
                    .thread
                    .try_enter_monitor_raw(vm_ctx.vm, vm_ctx.gc, HeapRef(ptr))
            };
            match try_enter_res {
                Ok(true) => {}
                Ok(false) => {
                    let Some(obj_gc) = GcObject::from_heap_ref_rooted(vm_ctx.gc, HeapRef(ptr))
                    else {
                        record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                        return;
                    };
                    let thread = vm_ctx.thread.clone();
                    // `bci == 0` can only originate from an instance `ACC_SYNCHRONIZED` entry
                    // prologue (operand stack is empty at BCI 0, so a `monitorenter` bytecode
                    // cannot appear at offset 0); resume at BCI 0 instead of advancing PC.
                    let maybe_res = if bci <= 0 {
                        run_async_gc_safe_coop_prologue(jit_ctx, vm_ctx, async move {
                            thread.enter_monitor(&obj_gc).await
                        })
                    } else {
                        run_async_gc_safe_coop(
                            jit_ctx,
                            vm_ctx,
                            async move { thread.enter_monitor(&obj_gc).await },
                            |()| None,
                        )
                    };
                    let Some(res) = maybe_res else {
                        return;
                    };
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
            // Use `try_enter_monitor_raw` (matching `jit_fast_monitorenter`) so a mirror biased
            // to another thread falls through to `run_async_gc_safe_coop_prologue`, which flushes
            // JIT TLAB state and publishes `shadow_frame_top` before bias revocation detaches.
            if let Ok(Some(Value::Object(Some(mirror)))) = class.object() {
                let try_res = {
                    #[cfg(not(target_family = "wasm"))]
                    let _suspend_hooks = ristretto_gc::handshake::SafepointHookGuard::suspend();
                    vm_ctx
                        .thread
                        .try_enter_monitor_raw(vm_ctx.vm, vm_ctx.gc, mirror.heap_ref())
                };
                match try_res {
                    Ok(true) => return mirror.header_ptr() as usize as i64,
                    Ok(false) => {
                        let ptr = mirror.header_ptr() as usize as i64;
                        let thread = vm_ctx.thread.clone();
                        let Some(res) =
                            run_async_gc_safe_coop_prologue(jit_ctx, vm_ctx, async move {
                                thread.enter_monitor(&mirror).await
                            })
                        else {
                            return 0;
                        };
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
            let Some(res) = run_async_gc_safe_coop_prologue(jit_ctx, vm_ctx, async move {
                let mirror = class.to_object(&thread).await?;
                let Value::Object(Some(reference)) = mirror else {
                    return Err(InternalError(
                        "Invalid synchronized class mirror".to_owned(),
                    ));
                };
                let ptr = reference.header_ptr() as usize as i64;
                thread.enter_monitor(&reference).await?;
                Ok(ptr)
            }) else {
                return 0;
            };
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
                if !(1..=FastJitContext::COOP_YIELD_SENTINEL).contains(&jit_ctx.pending_exception) {
                    record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
                }
                return;
            }

            let raw_u64 = ptr as usize as u64;

            // 1. Top-of-stack thin-lock exit fallback (concurrent GC header update or contended
            //    `11` state): clear `LOCK_MASK` (`01|11 -> 00`) with Release ordering and pop any
            //    outer thin lock back into `thin_lock_obj`.
            if jit_ctx.thin_lock_obj == raw_u64 {
                if jit_ctx.thin_lock_depth > 1 {
                    jit_ctx.thin_lock_depth -= 1;
                    return;
                }
                let prev_len =
                    (jit_ctx.thin_lock_prev_len as usize).min(FastJitContext::THIN_LOCK_PREV_SLOTS);
                if prev_len > 0 {
                    let next_len = prev_len - 1;
                    jit_ctx.thin_lock_prev_len = u32::try_from(next_len).unwrap_or(0);
                    jit_ctx.thin_lock_obj = jit_ctx
                        .thin_lock_prev_objs
                        .get(next_len)
                        .copied()
                        .unwrap_or(0);
                    jit_ctx.thin_lock_depth = jit_ctx
                        .thin_lock_prev_depths
                        .get(next_len)
                        .copied()
                        .unwrap_or(0);
                } else {
                    jit_ctx.thin_lock_obj = 0;
                    jit_ctx.thin_lock_depth = 0;
                }
                if release_thin_lock_header(ptr, jit_ctx.bias_mark_pattern) {
                    return;
                }
                // Header was already inflated; fall through to step 3 (`exit_monitor_raw`).
            }

            // 2. Non-LIFO thin-lock exit (unlocking an outer object while holding an inner one).
            let prev_len =
                (jit_ctx.thin_lock_prev_len as usize).min(FastJitContext::THIN_LOCK_PREV_SLOTS);
            for i in (0..prev_len).rev() {
                if jit_ctx.thin_lock_prev_objs.get(i).copied() == Some(raw_u64) {
                    if let Some(depth_slot) = jit_ctx.thin_lock_prev_depths.get_mut(i)
                        && *depth_slot > 1
                    {
                        *depth_slot -= 1;
                        return;
                    }
                    for j in i..prev_len.saturating_sub(1) {
                        let next_obj = jit_ctx.thin_lock_prev_objs.get(j + 1).copied().unwrap_or(0);
                        let next_depth = jit_ctx
                            .thin_lock_prev_depths
                            .get(j + 1)
                            .copied()
                            .unwrap_or(0);
                        if let Some(o_slot) = jit_ctx.thin_lock_prev_objs.get_mut(j) {
                            *o_slot = next_obj;
                        }
                        if let Some(d_slot) = jit_ctx.thin_lock_prev_depths.get_mut(j) {
                            *d_slot = next_depth;
                        }
                    }
                    jit_ctx.thin_lock_prev_len = u32::try_from(prev_len - 1).unwrap_or(0);
                    if release_thin_lock_header(ptr, jit_ctx.bias_mark_pattern) {
                        return;
                    }
                    break;
                }
            }

            // 3. Inflated monitor exit via zero-rooting raw fast path (zero `GlobalRoots` churn).
            if let Err(err) = vm_ctx
                .thread
                .exit_monitor_raw(vm_ctx.vm, vm_ctx.gc, HeapRef(ptr))
                && !(1..=FastJitContext::COOP_YIELD_SENTINEL).contains(&jit_ctx.pending_exception)
            {
                record_error(jit_ctx, vm_ctx, bci, err);
            }
        }),
    );
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use ristretto_classloader::Object;
    use ristretto_types::Thread as _;

    #[expect(
        clippy::too_many_lines,
        reason = "covers thin-lock enter/reenter/exit, NPE, and FastJitContext setup in one test"
    )]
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
            #[cfg(not(target_family = "wasm"))]
            fast_jni_pin: None,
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
            thin_lock_prev_len: 0,
            thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_pad: 0,
            jit_stack_ptr: std::ptr::null_mut(),
            coop_budget: 0,
            coop_yield_pending: 0,
            bias_mark_pattern: 0,
            class_mirrors: std::ptr::null(),
            native_mem_occupancy: std::ptr::null(),
            cached_jni_env: std::ptr::null_mut(),
            gc_slot_state: std::ptr::null_mut(),
            gc_slot_shadow_frame_top: std::ptr::null_mut(),
            gc_slot_tlab_epoch: std::ptr::null(),
            instance_meta: std::ptr::null(),
            primary_displays: std::ptr::null(),
            native_mem_regions: std::ptr::null(),
            copy_memory_fast: std::ptr::null(),
            native_mem_last_slot: 0,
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

        // 7. Nested enter on a second object stays thin-locked on the 8-slot stack (no inflation),
        //    supports A -> B -> A re-entrancy and non-LIFO exits cleanly!
        jit_fast_monitorenter(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_obj, raw1 as u64);
        assert_eq!(jit_ctx.thin_lock_prev_len, 0);
        jit_fast_monitorenter(ctx_ptr, 0, raw2);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_obj, raw2 as u64);
        assert_eq!(jit_ctx.thin_lock_prev_len, 1);
        assert_eq!(jit_ctx.thin_lock_prev_objs[0], raw1 as u64);
        // Re-enter outer raw1 while raw2 is top-of-stack (`A -> B -> A`).
        jit_fast_monitorenter(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_prev_depths[0], 2);
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_prev_depths[0], 1);
        // Non-LIFO exit of raw1 before raw2.
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_prev_len, 0);
        assert_eq!(jit_ctx.thin_lock_obj, raw2 as u64);
        jit_fast_monitorexit(ctx_ptr, 0, raw2);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_obj, 0);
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn inflated_monitor_deflates_after_uncontended_releases_and_stays_inflated_after_wait()
    -> crate::Result<()> {
        use ristretto_gc::header::INFLATED_LOCK_BIT;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let obj_class = thread.class("java/lang/Object").await?;

        // 1. An inflated monitor that never contends or calls `wait()` deflates back to unlocked
        //    (`00`) after 2 consecutive uncontended releases so JIT thin-locking resumes!
        let val = Value::from_object(gc, Object::new(obj_class.clone())?);
        let Value::Object(Some(obj)) = &val else {
            return Err(InternalError("expected object".to_owned()));
        };
        assert!(thread.try_enter_monitor_raw(&vm, gc, obj.heap_ref())?);
        // SAFETY: `obj` is rooted.
        let lock_bits_inflated =
            unsafe { (*obj.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(lock_bits_inflated, INFLATED_LOCK_BIT);
        thread.exit_monitor_raw(&vm, gc, obj.heap_ref())?;
        // After 1st uncontended release, still inflated (hysteresis threshold = 2).
        // SAFETY: `obj` is rooted.
        let lock_bits_after_first =
            unsafe { (*obj.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(lock_bits_after_first, INFLATED_LOCK_BIT);
        // After 2nd consecutive uncontended acquire/release, header deflates back to `00`!
        assert!(thread.try_enter_monitor_raw(&vm, gc, obj.heap_ref())?);
        thread.exit_monitor_raw(&vm, gc, obj.heap_ref())?;
        // SAFETY: `obj` is rooted.
        let lock_bits_deflated =
            unsafe { (*obj.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(lock_bits_deflated, 0);

        // 2. A monitor that has participated in `Object.wait()` never deflates back to thin.
        let val_wait = Value::from_object(gc, Object::new(obj_class)?);
        let Value::Object(Some(obj_wait)) = &val_wait else {
            return Err(InternalError("expected wait object".to_owned()));
        };
        thread.enter_monitor(obj_wait).await?;
        let monitor_id = ristretto_intrinsics::get_monitor_id(obj_wait)
            .ok_or_else(|| InternalError("missing monitor id".to_owned()))?;
        let monitor = vm.monitor_registry().monitor(monitor_id);
        let _ = monitor
            .wait_timeout(thread.id(), std::time::Duration::from_millis(1))
            .await?;
        thread.exit_monitor(obj_wait)?;
        for _ in 0..3 {
            assert!(thread.try_enter_monitor_raw(&vm, gc, obj_wait.heap_ref())?);
            thread.exit_monitor_raw(&vm, gc, obj_wait.heap_ref())?;
        }
        // SAFETY: `obj_wait` is rooted.
        let wait_bits =
            unsafe { (*obj_wait.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(wait_bits, INFLATED_LOCK_BIT);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn release_thin_lock_preserves_inflated_bit_and_try_enter_revokes_unheld_bias()
    -> crate::Result<()> {
        use ristretto_gc::header::{BIAS_OWNER_SHIFT, INFLATED_LOCK_BIT};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let gc_ctx = thread.gc_context().expect("gc context");
        let obj_class = thread.class("java/lang/Object").await?;

        // 1. `try_enter_monitor` / `try_inflate_monitor_sync` on an unheld object biased to another
        //    thread ID revokes the bias and acquires the monitor synchronously.
        let val_biased = Value::from_object(gc, Object::new(obj_class.clone())?);
        let Value::Object(Some(obj_biased)) = &val_biased else {
            return Err(InternalError("expected biased object".to_owned()));
        };
        let foreign_bias = (99u64 << BIAS_OWNER_SHIFT) | THIN_LOCK_BIT;
        // SAFETY: `obj_biased` is rooted for the duration of this test.
        unsafe {
            (*obj_biased.header_ptr())
                .mark_word
                .fetch_or(foreign_bias, Ordering::AcqRel);
        }
        assert!(thread.try_enter_monitor(obj_biased)?);
        // SAFETY: `obj_biased` is rooted.
        let bits =
            unsafe { (*obj_biased.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(bits, INFLATED_LOCK_BIT);
        thread.exit_monitor(obj_biased)?;

        // 2. If `jit_fast_monitorexit` encounters an already-inflated header (`INFLATED_LOCK_BIT`)
        //    while `thin_lock_obj` still points at it, it must NOT clear `INFLATED_LOCK_BIT` and
        //    must fall through to `exit_monitor_raw`.
        let val_inf = Value::from_object(gc, Object::new(obj_class)?);
        let Value::Object(Some(obj_inf)) = &val_inf else {
            return Err(InternalError("expected inflated object".to_owned()));
        };
        assert!(thread.try_enter_monitor_raw(&vm, gc, obj_inf.heap_ref())?);
        let raw_inf = obj_inf.header_ptr() as usize as i64;
        let mut vm_ctx = FastVmContext {
            gc,
            gc_ctx,
            vm: &vm,
            thread: &thread,
            entry_shadow_frame_top: std::ptr::null(),
            pending_exception_root: None,
            pending_host_error: None,
            #[cfg(not(target_family = "wasm"))]
            fast_jni_pin: None,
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
            thin_lock_obj: raw_inf as u64,
            thin_lock_depth: 1,
            thin_lock_prev_len: 0,
            thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_pad: 0,
            jit_stack_ptr: std::ptr::null_mut(),
            coop_budget: 0,
            coop_yield_pending: 0,
            bias_mark_pattern: 0,
            class_mirrors: std::ptr::null(),
            native_mem_occupancy: std::ptr::null(),
            cached_jni_env: std::ptr::null_mut(),
            gc_slot_state: std::ptr::null_mut(),
            gc_slot_shadow_frame_top: std::ptr::null_mut(),
            gc_slot_tlab_epoch: std::ptr::null(),
            instance_meta: std::ptr::null(),
            primary_displays: std::ptr::null(),
            native_mem_regions: std::ptr::null(),
            copy_memory_fast: std::ptr::null(),
            native_mem_last_slot: 0,
        };
        jit_fast_monitorexit(&raw mut jit_ctx, 0, raw_inf);
        assert_eq!(jit_ctx.pending_exception, 0);
        assert_eq!(jit_ctx.thin_lock_obj, 0);
        // Header stays `INFLATED_LOCK_BIT` after 1st uncontended release (never cleared to 00 by
        // `release_thin_lock_header`).
        // SAFETY: `obj_inf` is rooted.
        let inf_after =
            unsafe { (*obj_inf.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(inf_after, INFLATED_LOCK_BIT);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn revoked_or_shared_monitor_does_not_deflate_into_bias_ping_pong() -> crate::Result<()> {
        use ristretto_gc::header::{BIAS_OWNER_SHIFT, INFLATED_LOCK_BIT};
        use ristretto_types::VM as _;

        let (vm, thread_a) = crate::test::thread().await?;
        let thread_b = vm.create_thread(vm.next_thread_id()?)?;
        let gc = vm.garbage_collector();
        let obj_class = thread_a.class("java/lang/Object").await?;

        // 1. After revoking a foreign bias via `try_enter_monitor`, repeated uncontended cycles
        //    keep `INFLATED_LOCK_BIT` set instead of deflating back to `00` and re-biasing.
        let val_revoked = Value::from_object(gc, Object::new(obj_class.clone())?);
        let Value::Object(Some(obj_revoked)) = &val_revoked else {
            return Err(InternalError("expected revoked object".to_owned()));
        };
        let foreign_bias = (99u64 << BIAS_OWNER_SHIFT) | THIN_LOCK_BIT;
        // SAFETY: `obj_revoked` is rooted for the duration of this test.
        unsafe {
            (*obj_revoked.header_ptr())
                .mark_word
                .fetch_or(foreign_bias, Ordering::AcqRel);
        }
        assert!(thread_a.try_enter_monitor(obj_revoked)?);
        thread_a.exit_monitor(obj_revoked)?;
        for _ in 0..4 {
            assert!(thread_a.try_enter_monitor_raw(&vm, gc, obj_revoked.heap_ref())?);
            thread_a.exit_monitor_raw(&vm, gc, obj_revoked.heap_ref())?;
        }
        // SAFETY: `obj_revoked` is rooted.
        let revoked_bits = unsafe {
            (*obj_revoked.header_ptr())
                .mark_word
                .load(Ordering::Acquire)
        } & LOCK_MASK;
        assert_eq!(revoked_bits, INFLATED_LOCK_BIT);

        // 2. Once two distinct threads have owned an inflated monitor, subsequent uncontended
        //    cycles by either thread keep `INFLATED_LOCK_BIT` set.
        let val_shared = Value::from_object(gc, Object::new(obj_class)?);
        let Value::Object(Some(obj_shared)) = &val_shared else {
            return Err(InternalError("expected shared object".to_owned()));
        };
        assert!(thread_a.try_enter_monitor_raw(&vm, gc, obj_shared.heap_ref())?);
        thread_a.exit_monitor_raw(&vm, gc, obj_shared.heap_ref())?;
        assert!(thread_b.try_enter_monitor_raw(&vm, gc, obj_shared.heap_ref())?);
        thread_b.exit_monitor_raw(&vm, gc, obj_shared.heap_ref())?;
        for _ in 0..4 {
            assert!(thread_b.try_enter_monitor_raw(&vm, gc, obj_shared.heap_ref())?);
            thread_b.exit_monitor_raw(&vm, gc, obj_shared.heap_ref())?;
        }
        // SAFETY: `obj_shared` is rooted.
        let shared_bits =
            unsafe { (*obj_shared.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
        assert_eq!(shared_bits, INFLATED_LOCK_BIT);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn jit_fast_monitorenter_static_syncs_tlab_before_bias_revocation() -> crate::Result<()> {
        use ristretto_gc::header::{BIAS_OWNER_SHIFT, INFLATED_LOCK_BIT};
        use std::sync::Arc;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let Some(gc_ctx) = thread.gc_context() else {
            return Err(InternalError("missing gc context".to_owned()));
        };
        let obj_class = thread.class("java/lang/Object").await?;
        let mirror_val = obj_class.to_object(&thread).await?;
        let Value::Object(Some(mirror)) = &mirror_val else {
            return Err(InternalError("expected Class mirror".to_owned()));
        };
        let foreign_bias = (99u64 << BIAS_OWNER_SHIFT) | THIN_LOCK_BIT;
        // SAFETY: `mirror` is rooted for the duration of this test.
        unsafe {
            (*mirror.header_ptr())
                .mark_word
                .fetch_or(foreign_bias, Ordering::AcqRel);
        }

        let owner = Arc::new(super::super::CompiledClassOwner {
            class: obj_class.clone(),
            class_file: Arc::new(obj_class.class_file().clone()),
            mh_thunk: None,
        });

        gc_ctx.with(|| -> crate::Result<()> {
            gc_ctx.with_tlab(|tlab, slot| tlab.refill(gc, slot, 128, true))?;
            let (cursor, limit, mw) = gc_ctx.jit_tlab_sync_in();
            assert!((limit as usize).saturating_sub(cursor as usize) >= 64);
            // Simulate an unflushed inline JIT bump before calling `jit_fast_monitorenter_static`
            // on a foreign-biased class mirror (which forces bias revocation + mutator detach).
            // SAFETY: remaining span >= 64 bytes.
            let bumped = unsafe { cursor.add(32) };

            let mut vm_ctx = FastVmContext {
                gc,
                gc_ctx,
                vm: &vm,
                thread: &thread,
                entry_shadow_frame_top: std::ptr::null(),
                pending_exception_root: None,
                pending_host_error: None,
                fast_jni_pin: None,
            };
            let mut jit_ctx = FastJitContext {
                tlab_cursor: bumped,
                tlab_limit: limit,
                tlab_span_start: cursor,
                alloc_mark_word: mw,
                local_alloc_objects: 1,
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
                vector_tids: std::ptr::null(),
                thin_lock_obj: 0,
                thin_lock_depth: 0,
                thin_lock_prev_len: 0,
                thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
                thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
                thin_lock_pad: 0,
                jit_stack_ptr: std::ptr::null_mut(),
                coop_budget: 0,
                coop_yield_pending: 0,
                bias_mark_pattern: 0,
                class_mirrors: std::ptr::null(),
                native_mem_occupancy: std::ptr::null(),
                cached_jni_env: std::ptr::null_mut(),
                gc_slot_state: std::ptr::null_mut(),
                gc_slot_shadow_frame_top: std::ptr::null_mut(),
                gc_slot_tlab_epoch: std::ptr::null(),
                instance_meta: std::ptr::null(),
                primary_displays: std::ptr::null(),
                native_mem_regions: std::ptr::null(),
                copy_memory_fast: std::ptr::null(),
                native_mem_last_slot: 0,
            };

            let ret = jit_fast_monitorenter_static(&raw mut jit_ctx, Arc::as_ptr(&owner).cast());
            assert_eq!(ret as usize, mirror.header_ptr() as usize);
            assert_eq!(jit_ctx.pending_exception, 0);
            // Bias revocation must have gone through the GC-safe path, flushing the pending
            // 32-byte bump and reloading fresh synchronized TLAB bounds (`span_start == cursor`).
            assert_eq!(jit_ctx.tlab_span_start, jit_ctx.tlab_cursor);
            assert_eq!(jit_ctx.local_alloc_objects, 0);
            let (slot_cur, _, _) = gc_ctx.jit_tlab_sync_in();
            assert_eq!(slot_cur, jit_ctx.tlab_cursor);
            assert_ne!(slot_cur, cursor);

            // SAFETY: `mirror` is rooted.
            let lock_bits =
                unsafe { (*mirror.header_ptr()).mark_word.load(Ordering::Acquire) } & LOCK_MASK;
            assert_eq!(lock_bits, INFLATED_LOCK_BIT);

            jit_fast_monitorexit(&raw mut jit_ctx, 0, ret);
            assert_eq!(jit_ctx.pending_exception, 0);
            Ok(())
        })?;
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises jit_fast_monitorenter_static unmaterialized/contended, non-LIFO thin-lock exits, and detach_inflate_all_hook"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn jit_fast_monitor_static_contended_non_lifo_exit_and_detach_hook() -> crate::Result<()>
    {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_8};
        use ristretto_classloader::Class;
        use ristretto_types::VM as _;

        let (vm, thread_a) = crate::test::thread().await?;
        let thread_b = vm.create_thread(vm.next_thread_id()?)?;
        let gc = vm.garbage_collector();
        let gc_ctx = thread_a.gc_context().expect("gc context");
        let obj_class = thread_a.class("java/lang/Object").await?;

        // Fresh class whose `java.lang.Class` mirror has NOT yet been materialized.
        let unmat_class = {
            let mut pool = ConstantPool::default();
            let this_cls = pool.add_class("JitStaticMonUnmat")?;
            let super_cls = pool.add_class("java/lang/Object")?;
            let cls = Class::from(
                None,
                ClassFile {
                    version: JAVA_8,
                    constant_pool: pool,
                    access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                    this_class: this_cls,
                    super_class: super_cls,
                    ..Default::default()
                },
            )?;
            cls.set_parent(Some(obj_class.clone()))?;
            cls.finalize_field_layout()?;
            thread_a.register_class(cls.clone()).await?;
            cls
        };
        let owner = std::sync::Arc::new(super::super::CompiledClassOwner {
            class: unmat_class.clone(),
            class_file: unmat_class.current_class_file(),
            mh_thunk: None,
        });
        let owner_ptr = std::sync::Arc::as_ptr(&owner).cast::<u8>();

        let val1 = Value::from_object(gc, Object::new(obj_class.clone())?);
        let val2 = Value::from_object(gc, Object::new(obj_class.clone())?);
        let val3 = Value::from_object(gc, Object::new(obj_class)?);
        let (Value::Object(Some(obj1)), Value::Object(Some(obj2)), Value::Object(Some(obj3))) =
            (&val1, &val2, &val3)
        else {
            panic!("expected objects");
        };
        let raw1 = obj1.header_ptr() as usize as i64;
        let raw2 = obj2.header_ptr() as usize as i64;
        let raw3 = obj3.header_ptr() as usize as i64;

        let mut vm_ctx = FastVmContext {
            gc,
            gc_ctx,
            vm: &vm,
            thread: &thread_a,
            entry_shadow_frame_top: std::ptr::null(),
            pending_exception_root: None,
            pending_host_error: None,
            #[cfg(not(target_family = "wasm"))]
            fast_jni_pin: None,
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
            thin_lock_prev_len: 0,
            thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
            thin_lock_pad: 0,
            jit_stack_ptr: std::ptr::null_mut(),
            coop_budget: 0,
            coop_yield_pending: 0,
            bias_mark_pattern: 0,
            class_mirrors: std::ptr::null(),
            native_mem_occupancy: std::ptr::null(),
            cached_jni_env: std::ptr::null_mut(),
            gc_slot_state: std::ptr::null_mut(),
            gc_slot_shadow_frame_top: std::ptr::null_mut(),
            gc_slot_tlab_epoch: std::ptr::null(),
            instance_meta: std::ptr::null(),
            primary_displays: std::ptr::null(),
            native_mem_regions: std::ptr::null(),
            copy_memory_fast: std::ptr::null(),
            native_mem_last_slot: 0,
        };
        let ctx_ptr: *mut FastJitContext = &raw mut jit_ctx;

        // 1. `jit_fast_monitorenter_static` slow path (mirror not materialized yet).
        let mirror_raw = jit_fast_monitorenter_static(ctx_ptr, owner_ptr);
        assert_ne!(mirror_raw, 0);
        jit_fast_monitorexit(ctx_ptr, 0, mirror_raw);
        assert_eq!(jit_ctx.pending_exception, 0);

        // 2. `jit_fast_monitorenter_static` fast path (mirror materialized, uncontended).
        let mirror_raw2 = jit_fast_monitorenter_static(ctx_ptr, owner_ptr);
        assert_eq!(mirror_raw2, mirror_raw);
        jit_fast_monitorexit(ctx_ptr, 0, mirror_raw2);

        // 3. `jit_fast_monitorenter_static` contended path: thread_b holds class mirror,
        //    releases it shortly after so thread_a blocks and succeeds.
        let Value::Object(Some(mirror_obj)) = unmat_class.object()?.expect("mirror") else {
            panic!("expected mirror");
        };
        assert!(thread_b.try_enter_monitor(&mirror_obj)?);
        let tb = thread_b.clone();
        let m_clone = mirror_obj.clone();
        let releaser = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            let _ = tb.exit_monitor(&m_clone);
        });
        let mirror_raw3 = jit_fast_monitorenter_static(ctx_ptr, owner_ptr);
        assert_eq!(mirror_raw3, mirror_raw);
        jit_fast_monitorexit(ctx_ptr, 0, mirror_raw3);
        let _ = releaser.await;

        // 4. Nested thin locks: LIFO pop (`prev_len > 0`) AND Non-LIFO outer unlock (`depth > 1`
        //    and `depth == 1` shift-down) + null monitorexit NPE!
        jit_fast_monitorexit(ctx_ptr, 0, 0);
        assert_ne!(jit_ctx.pending_exception, 0);
        jit_ctx.pending_exception = 0;
        vm_ctx.pending_exception_root = None;

        // Simulate 3 nested thin locks: obj1 (depth 2) -> obj2 (depth 1) -> obj3 (depth 1).
        // SAFETY: obj1, obj2, obj3 are rooted `GcObject`s.
        unsafe {
            assert!(try_acquire_thin_or_biased(
                &mut jit_ctx,
                obj1.header_ptr(),
                raw1 as u64,
                0
            ));
            jit_ctx.thin_lock_obj = 0;
            jit_ctx.thin_lock_depth = 0;
            assert!(try_acquire_thin_or_biased(
                &mut jit_ctx,
                obj2.header_ptr(),
                raw2 as u64,
                0
            ));
            jit_ctx.thin_lock_obj = 0;
            jit_ctx.thin_lock_depth = 0;
            assert!(try_acquire_thin_or_biased(
                &mut jit_ctx,
                obj3.header_ptr(),
                raw3 as u64,
                0
            ));
        }
        jit_ctx.thin_lock_prev_objs[0] = raw1 as u64;
        jit_ctx.thin_lock_prev_depths[0] = 2;
        jit_ctx.thin_lock_prev_objs[1] = raw2 as u64;
        jit_ctx.thin_lock_prev_depths[1] = 1;
        jit_ctx.thin_lock_prev_len = 2;
        jit_ctx.thin_lock_obj = raw3 as u64;
        jit_ctx.thin_lock_depth = 1;

        // Non-LIFO decrement depth of obj1 (2 -> 1).
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_prev_depths[0], 1);
        // Non-LIFO full release of obj1 (shifts obj2 down to index 0).
        jit_fast_monitorexit(ctx_ptr, 0, raw1);
        assert_eq!(jit_ctx.thin_lock_prev_len, 1);
        assert_eq!(jit_ctx.thin_lock_prev_objs[0], raw2 as u64);
        // LIFO release of top obj3 (pops obj2 into thin_lock_obj!).
        jit_fast_monitorexit(ctx_ptr, 0, raw3);
        assert_eq!(jit_ctx.thin_lock_obj, raw2 as u64);
        assert_eq!(jit_ctx.thin_lock_prev_len, 0);

        // 5. `detach_inflate_all_hook` inflates active thin lock obj2, then exit cleans it up.
        detach_inflate_all_hook(ctx_ptr.cast::<()>());
        assert_eq!(jit_ctx.thin_lock_obj, 0);
        jit_fast_monitorexit(ctx_ptr, 0, raw2);
        assert_eq!(jit_ctx.pending_exception, 0);
        drop(owner);
        Ok(())
    }
}
