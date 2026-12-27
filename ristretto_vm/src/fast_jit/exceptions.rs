use super::{
    FastVmContext, arc_method_from_ptr, arc_owner_from_ptr, ctx_and_vm, guard_ffi,
    run_async_gc_safe,
};
use crate::Error::InternalError;
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NullPointerException, StackOverflowError,
};
use crate::Thread;
use crate::instruction::{convert_error_to_throwable, is_instance_of, resolve_symbolic_class};
use ristretto_classloader::{Class, GcObject, Value};
use ristretto_gc::{HeapRef, ObjectHeader};
use ristretto_jit::fast::{FastIcTable, FastJitContext, FastShadowFrame};
use std::sync::Arc;

pub(crate) type SyncedFastFrame = (Arc<Class>, Arc<ristretto_classloader::Method>, usize);

fn expand_inline_frames(sf: &FastShadowFrame) -> (usize, Vec<SyncedFastFrame>) {
    let cur_bci = sf.current_bci as usize;
    if sf.inline_frame_id == 0 || sf.ic_table_ptr == 0 {
        return (cur_bci, Vec::new());
    }
    // SAFETY: `ic_table_ptr` points to the pinned `FastIcTable` owned by the active `FastFunction`.
    let ic_table = unsafe { &*(sf.ic_table_ptr as *const FastIcTable) };
    let mut chain = Vec::new();
    let mut id = sf.inline_frame_id;
    let mut depth = 0usize;
    while id != 0 && depth < 16 {
        let Some(entry) = ic_table.inline_frames.get((id - 1) as usize) else {
            break;
        };
        chain.push(*entry);
        id = entry.parent;
        depth += 1;
    }
    chain.reverse();
    let Some(first) = chain.first() else {
        return (cur_bci, Vec::new());
    };
    let outer_bci = first.caller_bci as usize;
    let mut frames = Vec::with_capacity(chain.len());
    for (i, entry) in chain.iter().enumerate() {
        if entry.class_ptr == 0 || entry.method_ptr == 0 {
            continue;
        }
        // SAFETY: `class_ptr` is retained in `ic_table.owners`.
        let owner = unsafe { arc_owner_from_ptr(entry.class_ptr as *const u8) };
        if owner.mh_thunk.is_some() {
            continue;
        }
        let next_bci = chain
            .get(i + 1)
            .map_or(cur_bci, |child| child.caller_bci as usize);
        let class = owner.class.clone();
        // SAFETY: `method_ptr` is retained in `ic_table.owners`.
        let method = unsafe { arc_method_from_ptr(entry.method_ptr) };
        frames.push((class, method, next_bci));
    }
    (outer_bci, frames)
}

/// Safe wrapper invoked under `thread.stack.read()` to expand an active
/// [`crate::thread::LazyShadowSegment`].
///
/// The `LazyShadowSegment` can only be constructed while a live [`FastStackSyncGuard`] pins the
/// thread's native stack frames, and `FastStackSyncGuard::drop` acquires `thread.stack.write()`
/// before returning to JIT code that could pop or mutate any frame in the segment.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn expand_lazy_shadow_segment(
    seg: &crate::thread::LazyShadowSegment,
) -> (Option<usize>, Vec<SyncedFastFrame>) {
    // SAFETY: caller holds `thread.stack.read()`, guaranteeing every `FastShadowFrame` in
    // `[entry_shadow_frame_top .. shadow_frame_top]` is live and immutable.
    unsafe {
        expand_shadow_chain(
            seg.shadow_frame_top as *const u8,
            seg.entry_shadow_frame_top as *const u8,
            seg.exclude_top_frame,
        )
    }
}

/// Walks a live `[entry_shadow_frame_top .. shadow_frame_top]` chain of stack-allocated
/// [`FastShadowFrame`]s and expands any inlined frames into `(entry_bci, extra_frames)`.
///
/// # Safety
/// Every node between `shadow_frame_top` and `entry_shadow_frame_top` must remain live and
/// immutable on the owning thread's native call stack for the duration of this call.
unsafe fn expand_shadow_chain(
    shadow_frame_top: *const u8,
    entry_shadow_frame_top: *const u8,
    exclude_top_frame: bool,
) -> (Option<usize>, Vec<SyncedFastFrame>) {
    let mut raw_frames: Vec<&FastShadowFrame> = Vec::new();
    let mut cur = shadow_frame_top;
    let cap = (ristretto_jit::fast::MAX_FAST_CALL_DEPTH as usize) + 64;
    while !cur.is_null() && cur != entry_shadow_frame_top && raw_frames.len() < cap {
        // SAFETY: caller guarantees every node in the chain is a live `FastShadowFrame`.
        let sf = unsafe { &*cur.cast::<FastShadowFrame>() };
        raw_frames.push(sf);
        cur = sf.prev;
    }
    raw_frames.reverse();
    if exclude_top_frame {
        raw_frames.pop();
    }

    let mut entry_bci: Option<usize> = None;
    let mut extra_frames: Vec<SyncedFastFrame> = Vec::new();
    for (idx, sf) in raw_frames.into_iter().enumerate() {
        if sf.class_ptr == 0 || sf.method_ptr == 0 {
            continue;
        }
        let (outer_bci, inlined) = expand_inline_frames(sf);
        // SAFETY: `class_ptr` is retained in `FastIcTable` for the lifetime of the active `FastFunction`.
        let owner = unsafe { arc_owner_from_ptr(sf.class_ptr as *const u8) };
        if owner.mh_thunk.is_none() {
            if idx == 0 {
                entry_bci = Some(outer_bci);
            } else {
                let class = owner.class.clone();
                // SAFETY: `method_ptr` is retained in `FastIcTable` for the lifetime of the active `FastFunction`.
                let method = unsafe { arc_method_from_ptr(sf.method_ptr) };
                extra_frames.push((class, method, outer_bci));
            }
        }
        extra_frames.extend(inlined);
    }
    (entry_bci, extra_frames)
}

/// RAII guard exposing active direct-JIT and inlined `FastShadowFrame`s to `thread.stack`
/// readers for the duration of a VM slow path or custom callback.
///
/// On native targets this records a zero-allocation lazy shadow segment (`O(1)`, 0 `Arc` clones,
/// 0 frame-pool checkouts) and materializes `Arc<Frame>`s strictly on demand when stack inspection
/// (`Thread::frames`, `Throwable.fillInStackTrace`, `StackWalker`, `AccessController`, etc.) runs.
#[cfg(not(target_family = "wasm"))]
pub(super) struct FastStackSyncGuard<'a> {
    thread: &'a Thread,
    action: crate::thread::LazyShadowGuardAction,
}

#[cfg(not(target_family = "wasm"))]
impl<'a> FastStackSyncGuard<'a> {
    #[inline]
    pub(super) fn enter(jit_ctx: &FastJitContext, vm_ctx: &FastVmContext<'a>) -> Self {
        Self::enter_inner(jit_ctx, vm_ctx, false)
    }

    #[inline]
    pub(super) fn enter_excluding_top(
        jit_ctx: &FastJitContext,
        vm_ctx: &FastVmContext<'a>,
    ) -> Self {
        Self::enter_inner(jit_ctx, vm_ctx, true)
    }

    #[inline]
    fn enter_inner(
        jit_ctx: &FastJitContext,
        vm_ctx: &FastVmContext<'a>,
        exclude_top_frame: bool,
    ) -> Self {
        let top = jit_ctx.shadow_frame_top;
        let entry_top = vm_ctx.entry_shadow_frame_top;
        let action = if top.is_null() || top == entry_top {
            crate::thread::LazyShadowGuardAction::Noop
        } else {
            vm_ctx.thread.push_lazy_shadow_segment(
                top as usize,
                entry_top as usize,
                exclude_top_frame,
            )
        };
        Self {
            thread: vm_ctx.thread,
            action,
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for FastStackSyncGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if !matches!(self.action, crate::thread::LazyShadowGuardAction::Noop) {
            self.thread.pop_lazy_shadow_segment(self.action);
        }
    }
}

/// Eager RAII guard used on `wasm32` where cooperative futures may suspend across `.await` points.
#[cfg(target_family = "wasm")]
pub(super) struct FastStackSyncGuard<'a> {
    thread: &'a Thread,
    pushed: usize,
}

#[cfg(target_family = "wasm")]
impl<'a> FastStackSyncGuard<'a> {
    pub(super) fn enter(jit_ctx: &FastJitContext, vm_ctx: &FastVmContext<'a>) -> Self {
        Self::enter_inner(jit_ctx, vm_ctx, false)
    }

    fn enter_inner(
        jit_ctx: &FastJitContext,
        vm_ctx: &FastVmContext<'a>,
        exclude_top_frame: bool,
    ) -> Self {
        // SAFETY: `shadow_frame_top..entry_shadow_frame_top` is live on the current stack.
        let (entry_bci, extra_frames) = unsafe {
            expand_shadow_chain(
                jit_ctx.shadow_frame_top,
                vm_ctx.entry_shadow_frame_top,
                exclude_top_frame,
            )
        };
        let pushed = vm_ctx
            .thread
            .sync_fast_shadow_frames(entry_bci, &extra_frames);
        Self {
            thread: vm_ctx.thread,
            pushed,
        }
    }
}

#[cfg(target_family = "wasm")]
impl Drop for FastStackSyncGuard<'_> {
    fn drop(&mut self) {
        if self.pushed > 0 {
            self.thread.unsync_fast_shadow_frames(self.pushed);
        }
    }
}

/// Owned counterpart of [`FastStackSyncGuard`] for `wasm32` cooperative futures that may suspend
/// across `.await` points and need the mirrored JIT frames to remain on `thread.stack` until the
/// suspended operation completes.
#[cfg(target_family = "wasm")]
pub(super) struct OwnedFastStackSyncGuard {
    thread: Arc<Thread>,
    pushed: usize,
}

#[cfg(target_family = "wasm")]
impl OwnedFastStackSyncGuard {
    pub(super) fn enter(
        jit_ctx: &FastJitContext,
        vm_ctx: &FastVmContext<'_>,
        exclude_top_frame: bool,
    ) -> Self {
        let mut guard = FastStackSyncGuard::enter_inner(jit_ctx, vm_ctx, exclude_top_frame);
        let thread = vm_ctx.thread.clone();
        let pushed = guard.pushed;
        guard.pushed = 0;
        Self { thread, pushed }
    }
}

#[cfg(target_family = "wasm")]
impl Drop for OwnedFastStackSyncGuard {
    fn drop(&mut self) {
        self.thread.unsync_fast_shadow_frames(self.pushed);
    }
}

/// Converts a VM error into a rooted Java throwable and installs it in `jit_ctx.pending_exception`.
pub(super) fn record_error(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    bci: i32,
    err: crate::Error,
) {
    if matches!(
        err,
        crate::Error::Exit(_)
            | crate::Error::ContinuationYield
            | crate::Error::ContinuationPreempt { .. }
    ) {
        jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
        vm_ctx.pending_exception_root = None;
        vm_ctx.pending_host_error = Some(err);
        return;
    }
    // Already-constructed Java Throwable: install directly without crossing the async bridge.
    if let crate::Error::Throwable(Value::Object(Some(obj))) = err {
        jit_ctx.pending_exception = obj.header_ptr() as usize as u64;
        vm_ctx.pending_exception_root = Some(obj);
        vm_ctx.pending_host_error = None;
        return;
    }
    // Only set the entry frame PC directly if no FastShadowFrame has been linked yet (e.g. early
    // prologue failure); otherwise `FastStackSyncGuard` inside `run_async_gc_safe` syncs exact
    // PCs for the entire direct-JIT and inlined call chain.
    if jit_ctx.shadow_frame_top == vm_ctx.entry_shadow_frame_top {
        let raw_bci = usize::try_from(bci & 0x1FFF_FFFF).unwrap_or(0);
        if let Ok(frame) = vm_ctx.thread.current_frame() {
            frame.set_program_counter(raw_bci);
        }
    }
    let thread = vm_ctx.thread.clone();
    let throwable_res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
        let _reserve = thread.stack_overflow_reserve();
        convert_error_to_throwable(&thread, err).await
    });
    match throwable_res {
        Ok(Value::Object(Some(obj))) => {
            jit_ctx.pending_exception = obj.header_ptr() as usize as u64;
            vm_ctx.pending_exception_root = Some(obj);
            vm_ctx.pending_host_error = None;
        }
        Ok(_) => {
            jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
            vm_ctx.pending_exception_root = None;
            vm_ctx.pending_host_error = Some(InternalError(
                "throwable conversion returned non-object".to_owned(),
            ));
        }
        Err(host_err) => {
            jit_ctx.pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
            vm_ctx.pending_exception_root = None;
            vm_ctx.pending_host_error = Some(host_err);
        }
    }
}

const FAST_THROW_NPE: usize = 0;
const FAST_THROW_AIOOBE: usize = 1;
const FAST_THROW_ARITH: usize = 2;
/// Matches `OpenJDK` `HotSpot`'s `-XX:+OmitStackTraceInFastThrow`: after this many throws of a
/// built-in JVM exception kind from JIT code, subsequent throws reuse a pre-allocated stackless
/// singleton without capturing a stack trace or entering the async Tokio bridge.
const FAST_THROW_OMIT_STACK_TRACE_THRESHOLD: u32 = 1024;

#[cold]
fn materialize_fast_throw_singleton(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &FastVmContext<'_>,
    kind: usize,
    class_name: &'static str,
) -> Option<usize> {
    let thread = vm_ctx.thread.clone();
    let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
        let _reserve = thread.stack_overflow_reserve();
        let exc = thread.object(class_name, "", &[] as &[Value]).await?;
        let ste_array_class = thread.class("[Ljava/lang/StackTraceElement;").await?;
        let empty_ste = Value::try_new_reference_array_async(
            thread.vm()?.garbage_collector(),
            &ste_array_class,
            0,
        )
        .await?;
        let _ = thread
            .try_invoke(
                "java.lang.Throwable",
                "setStackTrace([Ljava/lang/StackTraceElement;)V",
                &[exc.clone(), empty_ste],
            )
            .await;
        if let Ok(mut throwable) = exc.as_object_mut() {
            let _ = throwable.set_value("backtrace", Value::Object(None));
            let _ = throwable.set_value("detailMessage", Value::Object(None));
            let _ = throwable.set_value("depth", Value::Int(0));
        }
        Ok::<_, crate::Error>(exc)
    });
    if let Ok(Value::Object(Some(obj))) = res {
        Some(vm_ctx.vm.cache_fast_throw_exception(kind, obj))
    } else {
        None
    }
}

#[inline]
fn try_fast_throw_cached(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    kind: usize,
    class_name: &'static str,
) -> bool {
    if vm_ctx.vm.is_debug_active() || vm_ctx.vm.jvmti_manager().is_active() {
        return false;
    }
    if let Some(ptr) = vm_ctx.vm.fast_throw_exception_ptr(kind) {
        jit_ctx.pending_exception = ptr as u64;
        vm_ctx.pending_exception_root = None;
        vm_ctx.pending_host_error = None;
        return true;
    }
    let prior = vm_ctx.vm.increment_fast_throw_count(kind);
    if prior >= FAST_THROW_OMIT_STACK_TRACE_THRESHOLD
        && let Some(ptr) = materialize_fast_throw_singleton(jit_ctx, vm_ctx, kind, class_name)
    {
        jit_ctx.pending_exception = ptr as u64;
        vm_ctx.pending_exception_root = None;
        vm_ctx.pending_host_error = None;
        return true;
    }
    false
}

pub(super) extern "C" fn jit_fast_throw_npe(ctx: *mut FastJitContext, bci: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_npe",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if try_fast_throw_cached(
                jit_ctx,
                vm_ctx,
                FAST_THROW_NPE,
                "java.lang.NullPointerException",
            ) {
                return;
            }
            record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
        }),
    );
}

pub(super) extern "C" fn jit_fast_throw_aioobe(
    ctx: *mut FastJitContext,
    bci: i32,
    index: i32,
    length: i32,
) {
    guard_ffi(
        ctx,
        "jit_fast_throw_aioobe",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if try_fast_throw_cached(
                jit_ctx,
                vm_ctx,
                FAST_THROW_AIOOBE,
                "java.lang.ArrayIndexOutOfBoundsException",
            ) {
                return;
            }
            record_error(
                jit_ctx,
                vm_ctx,
                bci,
                ArrayIndexOutOfBoundsException {
                    index,
                    length: length.max(0) as usize,
                }
                .into(),
            );
        }),
    );
}

pub(super) extern "C" fn jit_fast_throw_arith(ctx: *mut FastJitContext, bci: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_arith",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if try_fast_throw_cached(
                jit_ctx,
                vm_ctx,
                FAST_THROW_ARITH,
                "java.lang.ArithmeticException",
            ) {
                return;
            }
            record_error(
                jit_ctx,
                vm_ctx,
                bci,
                ArithmeticException("/ by zero".to_owned()).into(),
            );
        }),
    );
}

pub(super) extern "C" fn jit_fast_throw_stack_overflow(ctx: *mut FastJitContext, bci: i32) {
    guard_ffi(
        ctx,
        "jit_fast_throw_stack_overflow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            record_error(
                jit_ctx,
                vm_ctx,
                bci,
                StackOverflowError("native call depth limit exceeded".to_owned()).into(),
            );
        }),
    );
}

pub(super) extern "C" fn jit_fast_athrow(ctx: *mut FastJitContext, bci: i32, exc: i64) {
    guard_ffi(
        ctx,
        "jit_fast_athrow",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            let gc = vm_ctx.gc.clone();
            let exc_addr = exc as usize;
            if exc_addr >= align_of::<ObjectHeader>()
                && exc_addr.is_multiple_of(align_of::<ObjectHeader>())
                && let Some(exc_obj) =
                    GcObject::from_heap_ref_rooted(&gc, HeapRef(exc_addr as *mut ObjectHeader))
            {
                jit_ctx.pending_exception = exc as u64;
                vm_ctx.pending_exception_root = Some(exc_obj);
                vm_ctx.pending_host_error = None;
            } else {
                record_error(jit_ctx, vm_ctx, bci, NullPointerException(None).into());
            }
        }),
    );
}

fn sync_match_exception_class(
    vm_ctx: &FastVmContext<'_>,
    caller_class: &Arc<Class>,
    exc_class: &Arc<Class>,
    catch_name: &str,
) -> Option<bool> {
    let caller_loader = caller_class.class_loader().ok().flatten();
    let is_java_bootstrap = catch_name.starts_with("java/");
    let mut cur = Some(Arc::clone(exc_class));
    while let Some(cls) = cur {
        if cls.name() == catch_name {
            if is_java_bootstrap {
                return Some(true);
            }
            let cls_loader = cls.class_loader().ok().flatten();
            let same_loader = match (&caller_loader, &cls_loader) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same_loader {
                return Some(true);
            }
        }
        cur = cls.parent().ok().flatten();
    }
    // Check if the catch class is already linked in CHA under a compatible loader so
    // non-matching handlers (e.g. `catch (ProcessorException)` seeing `NullPointerException`)
    // also return `false` synchronously without entering `tokio::block_on`.
    if let Some(compiler) = vm_ctx.vm.compiler() {
        let linked = compiler.find_linked_class(catch_name, |c| {
            let c_loader = c.class_loader().ok().flatten();
            match (&caller_loader, &c_loader) {
                (_, None) => true,
                (Some(a), Some(b)) => {
                    Arc::ptr_eq(a, b)
                        || b.loader_type()
                            == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
                }
                (None, Some(b)) => {
                    b.loader_type() == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
                }
            }
        });
        if let Some(catch_cls) = linked
            && (catch_cls
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::PUBLIC)
                || caller_class
                    .same_runtime_package(&catch_cls)
                    .unwrap_or(false))
        {
            return Some(crate::jit::cha::is_class_assignable_to(
                exc_class, &catch_cls,
            ));
        }
    }
    None
}

pub(super) extern "C" fn jit_fast_exception_matches(
    ctx: *mut FastJitContext,
    class_ptr: *const u8,
    catch_type_idx: i32,
) -> i32 {
    guard_ffi(
        ctx,
        "jit_fast_exception_matches",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if vm_ctx.pending_host_error.is_some()
                || jit_ctx.pending_exception <= FastJitContext::COOP_YIELD_SENTINEL
                    && jit_ctx.pending_exception != 0
            {
                return -1;
            }
            let exc_addr = jit_ctx.pending_exception as usize;
            if exc_addr == 0 {
                return 0;
            }
            if catch_type_idx == 0 {
                return 1;
            }
            // SAFETY: `class_ptr` is an `Arc<CompiledClassOwner>` pointer retained by the compiled function's IC table.
            let owner = unsafe { arc_owner_from_ptr(class_ptr) };
            let caller_class = &owner.class;
            let caller_cf = &owner.class_file;

            // Zero-async synchronous fast path: read `exc.type_id` directly from the live
            // rooted exception header and resolve exact/superclass/CHA-linked matches without
            // entering `tokio::block_in_place` or `FastStackSyncGuard`.
            if exc_addr >= align_of::<ObjectHeader>()
                && exc_addr.is_multiple_of(align_of::<ObjectHeader>())
                && let Ok(cp_index) = u16::try_from(catch_type_idx)
                && let Ok(catch_name) = caller_cf.constant_pool.try_get_class(cp_index)
            {
                // SAFETY: `exc_addr` is rooted either in `vm_ctx.pending_exception_root` or in
                // `VM::fast_throw_exceptions`.
                let exc_tid = unsafe { (*(exc_addr as *const ObjectHeader)).type_id };
                if let Some(exc_class) = crate::jit::cha::class_for_type_id(vm_ctx.gc, exc_tid)
                    && let Some(matched) = sync_match_exception_class(
                        vm_ctx,
                        caller_class,
                        &exc_class,
                        &catch_name.to_str_lossy(),
                    )
                {
                    return i32::from(matched);
                }
            }

            let exc_obj = if let Some(root) = vm_ctx.pending_exception_root.clone() {
                root
            } else if exc_addr >= align_of::<ObjectHeader>()
                && exc_addr.is_multiple_of(align_of::<ObjectHeader>())
                && let Some(rooted) = GcObject::from_heap_ref_rooted(
                    vm_ctx.gc,
                    HeapRef(exc_addr as *mut ObjectHeader),
                )
            {
                rooted
            } else {
                return 0;
            };
            let caller_class = owner.class.clone();
            let caller_cf = owner.class_file.clone();
            let thread = vm_ctx.thread.clone();
            let res = run_async_gc_safe(jit_ctx, vm_ctx, async move {
                let cp_index = u16::try_from(catch_type_idx)?;
                let class_name = caller_cf.constant_pool.try_get_class(cp_index)?;
                let catch_class =
                    resolve_symbolic_class(&thread, &caller_class, class_name).await?;
                let ok = is_instance_of(&thread, &exc_obj, &catch_class).await?;
                Ok::<_, crate::Error>(i32::from(ok))
            });
            match res {
                Ok(matched) => matched,
                Err(err) => {
                    record_error(jit_ctx, vm_ctx, 0, err);
                    -1
                }
            }
        }),
    )
}

pub(super) extern "C" fn jit_fast_take_exception(ctx: *mut FastJitContext) -> i64 {
    guard_ffi(
        ctx,
        "jit_fast_take_exception",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: JIT passes the live `FastJitContext` pinned on the stack of `execute_fast`.
            let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
            if vm_ctx.pending_host_error.is_some()
                || jit_ctx.pending_exception <= FastJitContext::COOP_YIELD_SENTINEL
                    && jit_ctx.pending_exception != 0
            {
                return 0;
            }
            let exc = jit_ctx.pending_exception as i64;
            jit_ctx.pending_exception = 0;
            let _ = vm_ctx.pending_exception_root.take();
            let _ = vm_ctx.pending_host_error.take();
            exc
        }),
    )
}
