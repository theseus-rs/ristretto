//! Direct native C-ABI JNI stub runtime bridge (`jit_fast_jni_enter` / `jit_fast_jni_exit`)
//! for primitive-only static JNI methods.

#![cfg(not(target_family = "wasm"))]

use super::async_bridge::{tlab_sync_in, tlab_sync_out};
use super::exceptions::record_error;
use super::monitor::inflate_current_thread_thin_lock;
use super::{FastVmContext, ctx_and_vm, guard_ffi};
use crate::jni::state::{JniEnvBox, JniRuntime, NativeCallEnvGuard};
use crate::jni::types::jobject;
use ristretto_classloader::{Class, Method};
use ristretto_gc::RawDetachState;
use ristretto_jit::fast::{
    FastJitContext, FastShadowFrame, JNI_DIRECT_STATE_SIZE, JniDirectEnvLayout,
};
use std::mem::offset_of;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

const _: () = assert!(size_of::<AtomicBool>() == 1);
const _: () = assert!(size_of::<AtomicU32>() == 4);
const _: () = assert!(size_of::<AtomicUsize>() == size_of::<usize>());

/// Returns the verified byte offsets inside `#[repr(C)] JniEnvBox` used by inline direct C-ABI
/// JNI stubs for zero-FFI fast enter/exit.
#[inline]
#[must_use]
pub(crate) const fn jni_direct_env_layout() -> JniDirectEnvLayout {
    JniDirectEnvLayout {
        native_call_depth_offset: offset_of!(JniEnvBox, native_call_depth) as i32,
        active_native_class_offset: offset_of!(JniEnvBox, active_native_class) as i32,
        active_native_method_offset: offset_of!(JniEnvBox, active_native_method) as i32,
        has_pending_exception_offset: offset_of!(JniEnvBox, has_pending_exception) as i32,
        has_local_refs_offset: offset_of!(JniEnvBox, has_local_refs) as i32,
    }
}

/// Owning RAII handle for a `jclass` global reference pinned inside a compiled direct JNI stub's
/// `FastIcTable::owners`, automatically deleting the global ref when the stub is dropped.
pub(crate) struct PinnedJniClassRef {
    runtime: Arc<JniRuntime>,
    handle: jobject,
}

// SAFETY: `jobject` is an opaque generation-tagged handle into `JniRuntime::global_refs`.
unsafe impl Send for PinnedJniClassRef {}
// SAFETY: `jobject` is an opaque generation-tagged handle into `JniRuntime::global_refs`.
unsafe impl Sync for PinnedJniClassRef {}

impl PinnedJniClassRef {
    #[inline]
    pub(crate) fn new(runtime: Arc<JniRuntime>, handle: jobject) -> Self {
        Self { runtime, handle }
    }

    #[inline]
    pub(crate) fn handle_addr(&self) -> usize {
        self.handle.addr()
    }
}

impl Drop for PinnedJniClassRef {
    fn drop(&mut self) {
        self.runtime.global_refs.delete(self.handle);
    }
}

/// Pinned metadata retained inside a compiled direct JNI stub's `FastIcTable::owners`.
pub(crate) struct JniDirectMeta {
    pub(crate) class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    pub(crate) _jclass_ref: PinnedJniClassRef,
}

/// Stack-allocated per-call state written by [`jit_fast_jni_enter`] and consumed by
/// [`jit_fast_jni_exit`] on the slow path of a compiled direct JNI stub.
enum JniDirectState {
    /// Lock-free pinned `JniEnvBox` fast-slow path (skips `env_state.lock()`, `owner_os_thread`,
    /// and skips `tlab_sync_in` on exit whenever `tlab_epoch` is unchanged).
    FastPinned {
        env_ptr: *mut JniEnvBox,
        saved_depth: u32,
        epoch_before: u64,
    },
    /// Full `NativeCallEnvGuard` + `RawDetachState` path for nested/foreign/shutdown cases.
    FullGuard {
        env_guard: NativeCallEnvGuard,
        detach: RawDetachState,
        prev_active_class: usize,
        prev_active_method: usize,
    },
}

const _: () = assert!(size_of::<JniDirectState>() <= JNI_DIRECT_STATE_SIZE as usize);
const _: () = assert!(align_of::<JniDirectState>() <= 8);

/// Enters a direct C-ABI JNI call when the inline lock-free fast path cannot proceed (first call
/// before pinning, pending JIT TLAB allocations, held thin locks, active safepoint, or nested/
/// foreign JNI scope).
#[expect(
    clippy::too_many_lines,
    reason = "handles both lock-free pinned fast enter and full NativeCallEnvGuard fallback in one GC-safe transition"
)]
pub(crate) extern "C" fn jit_fast_jni_enter(
    ctx: *mut FastJitContext,
    state_ptr: *mut u8,
    meta_ptr: *const u8,
) -> *mut u8 {
    enum EnterPlan<'a> {
        FastPinned {
            gc_ctx: &'a ristretto_gc::ExecutionContext,
            env_ptr: *mut JniEnvBox,
            epoch_before: u64,
        },
        FullGuard {
            gc_ctx: &'a ristretto_gc::ExecutionContext,
            env_guard: NativeCallEnvGuard,
            env_ptr: *mut u8,
            prev_active_class: usize,
            prev_active_method: usize,
        },
    }

    guard_ffi(
        ctx,
        "jit_fast_jni_enter",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: `meta_ptr` points to a pinned `Arc<JniDirectMeta>` in the stub's `FastIcTable`.
            let meta = unsafe { &*meta_ptr.cast::<JniDirectMeta>() };
            let class_addr = Arc::as_ptr(&meta.class) as usize;
            let method_addr = Arc::as_ptr(&meta.method) as usize;

            let plan = {
                // SAFETY: `ctx` is live and unaliased before detaching.
                let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                if jit_ctx.thin_lock_obj != 0 {
                    inflate_current_thread_thin_lock(jit_ctx, vm_ctx);
                }
                if jit_ctx.tlab_cursor != jit_ctx.tlab_span_start
                    || jit_ctx.local_alloc_objects != 0
                {
                    tlab_sync_out(jit_ctx, vm_ctx);
                } else {
                    vm_ctx
                        .gc_ctx
                        .jit_publish_shadow_frame_top(jit_ctx.shadow_frame_top.cast());
                }

                // Lazily pin this thread's persistent `JniEnvBox` once per `execute_fast` (or
                // reuse the inherited enclosing OS-thread pin already in `cached_jni_env`) so
                // subsequent direct JNI calls execute completely inline without FFI or locks.
                if jit_ctx.cached_jni_env.is_null()
                    && vm_ctx.fast_jni_pin.is_none()
                    && let Some(pin) = vm_ctx
                        .vm
                        .jni_runtime()
                        .try_acquire_fast_jni_pin(vm_ctx.thread)
                {
                    jit_ctx.cached_jni_env = pin.env_ptr().cast::<u8>();
                    vm_ctx.fast_jni_pin = Some(pin);
                }

                let pinned_env = (!jit_ctx.cached_jni_env.is_null())
                    .then(|| jit_ctx.cached_jni_env.cast::<JniEnvBox>());
                let fast_ok = if let Some(env_ptr) = pinned_env {
                    // SAFETY: `env_ptr` is kept alive by `vm_ctx.fast_jni_pin` or an enclosing
                    // same-OS-thread `FastJniPin` on this synchronous call stack.
                    let env_ref = unsafe { &*env_ptr };
                    env_ref
                        .native_call_depth
                        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                } else {
                    false
                };

                if fast_ok && let Some(env_ptr) = pinned_env {
                    // SAFETY: `env_ptr` is kept alive by `vm_ctx.fast_jni_pin` and we transitioned
                    // `native_call_depth` `0 -> 1`.
                    let env_ref = unsafe { &*env_ptr };
                    env_ref
                        .active_native_class
                        .store(class_addr, Ordering::Release);
                    env_ref
                        .active_native_method
                        .store(method_addr, Ordering::Release);
                    let epoch_before = vm_ctx.gc_ctx.jit_tlab_epoch();
                    EnterPlan::FastPinned {
                        gc_ctx: vm_ctx.gc_ctx,
                        env_ptr,
                        epoch_before,
                    }
                } else {
                    let env_guard = vm_ctx
                        .vm
                        .jni_runtime()
                        .enter_native_call(vm_ctx.thread.clone());
                    let env_box = env_guard.env_box();
                    let env_ptr = env_guard.env_ptr().cast::<u8>();
                    let prev_cls = env_box
                        .active_native_class
                        .swap(class_addr, Ordering::AcqRel);
                    let prev_method = env_box
                        .active_native_method
                        .swap(method_addr, Ordering::AcqRel);
                    EnterPlan::FullGuard {
                        gc_ctx: vm_ctx.gc_ctx,
                        env_guard,
                        env_ptr,
                        prev_active_class: prev_cls,
                        prev_active_method: prev_method,
                    }
                }
            };

            match plan {
                EnterPlan::FastPinned {
                    gc_ctx,
                    env_ptr,
                    epoch_before,
                } => {
                    let saved_depth = gc_ctx.suspend_attach_state_only();
                    // SAFETY: `state_ptr` is an 8-byte-aligned stack slot of `JNI_DIRECT_STATE_SIZE`
                    // bytes allocated by the compiled direct JNI stub and consumed by `jit_fast_jni_exit`.
                    unsafe {
                        state_ptr
                            .cast::<JniDirectState>()
                            .write(JniDirectState::FastPinned {
                                env_ptr,
                                saved_depth,
                                epoch_before,
                            });
                    }
                    env_ptr.cast::<u8>()
                }
                EnterPlan::FullGuard {
                    gc_ctx,
                    env_guard,
                    env_ptr,
                    prev_active_class,
                    prev_active_method,
                } => {
                    // Call `begin_detach_raw` with NO `&mut FastJitContext` alive so detach hooks cannot alias.
                    let detach = gc_ctx.begin_detach_raw();
                    // SAFETY: `state_ptr` is an 8-byte-aligned stack slot of `JNI_DIRECT_STATE_SIZE`
                    // bytes allocated by the compiled direct JNI stub and consumed by `jit_fast_jni_exit`.
                    unsafe {
                        state_ptr
                            .cast::<JniDirectState>()
                            .write(JniDirectState::FullGuard {
                                env_guard,
                                detach,
                                prev_active_class,
                                prev_active_method,
                            });
                    }
                    env_ptr
                }
            }
        }),
    )
}

/// Exits a direct C-ABI JNI call entered via [`jit_fast_jni_enter`].
pub(crate) extern "C" fn jit_fast_jni_exit(ctx: *mut FastJitContext, state_ptr: *mut u8) {
    guard_ffi(
        ctx,
        "jit_fast_jni_exit",
        std::panic::AssertUnwindSafe(|| {
            // SAFETY: `state_ptr` was initialized by the paired `jit_fast_jni_enter` call.
            let state = unsafe { state_ptr.cast::<JniDirectState>().read() };
            // SAFETY: `ctx` is live; extract `gc_ctx` before re-attaching.
            let gc_ctx = unsafe { (*(*ctx).vm_ctx.cast::<FastVmContext<'_>>()).gc_ctx };
            match state {
                JniDirectState::FastPinned {
                    env_ptr,
                    saved_depth,
                    epoch_before,
                } => {
                    gc_ctx.resume_attach_state_only(saved_depth);
                    finish_pinned_jni_exit(ctx, env_ptr, epoch_before);
                }
                JniDirectState::FullGuard {
                    env_guard,
                    detach,
                    prev_active_class,
                    prev_active_method,
                } => {
                    // SAFETY: `detach` came from `begin_detach_raw` on this same thread and context.
                    unsafe {
                        gc_ctx.end_detach_raw(detach);
                    }
                    let env_box = env_guard.env_box();
                    env_box
                        .active_native_class
                        .store(prev_active_class, Ordering::Release);
                    env_box
                        .active_native_method
                        .store(prev_active_method, Ordering::Release);
                    let pending = env_box.take_pending_exception();
                    drop(env_guard);

                    // SAFETY: re-attached and `env_guard` dropped; safe to reborrow `&mut FastJitContext`.
                    let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
                    tlab_sync_in(jit_ctx, vm_ctx);
                    if let Some(throwable) = pending {
                        record_jni_pending_exception(jit_ctx, vm_ctx, throwable);
                    }
                }
            }
        }),
    );
}

/// Cold slow-exit helper invoked by the inline direct-JNI fast path when the collector was
/// `MUTATOR_SCANNING` on re-attach, a GC scan/upcall modified `tlab_epoch`, or the native call
/// created local references or threw a pending JNI exception.
pub(crate) extern "C" fn jit_fast_jni_inline_exit_slow(
    ctx: *mut FastJitContext,
    env_ptr: *mut u8,
    saved_depth: u32,
    epoch_before: u64,
    already_reattached: u32,
) {
    guard_ffi(
        ctx,
        "jit_fast_jni_inline_exit_slow",
        std::panic::AssertUnwindSafe(|| {
            if already_reattached == 0 {
                // SAFETY: `ctx` is live; extract `gc_ctx` before re-attaching.
                let gc_ctx = unsafe { (*(*ctx).vm_ctx.cast::<FastVmContext<'_>>()).gc_ctx };
                gc_ctx.resume_attach_state_only(saved_depth);
            }
            finish_pinned_jni_exit(ctx, env_ptr.cast::<JniEnvBox>(), epoch_before);
        }),
    );
}

#[inline]
fn finish_pinned_jni_exit(ctx: *mut FastJitContext, env_ptr: *mut JniEnvBox, epoch_before: u64) {
    // SAFETY: `env_ptr` is pinned by `vm_ctx.fast_jni_pin` for the entire `execute_fast` call.
    let env_box = unsafe { &*env_ptr };
    env_box.active_native_class.store(0, Ordering::Release);
    env_box.active_native_method.store(0, Ordering::Release);
    let pending = env_box.take_pending_exception();
    if env_box.has_local_refs.swap(false, Ordering::AcqRel) {
        env_box.local_refs.lock().clear();
    }
    env_box.native_call_depth.store(0, Ordering::Release);

    // SAFETY: thread is re-attached and `env_box` references are released; safe to reborrow ctx.
    let (jit_ctx, vm_ctx) = unsafe { ctx_and_vm(ctx) };
    if vm_ctx.gc_ctx.jit_tlab_epoch() != epoch_before {
        tlab_sync_in(jit_ctx, vm_ctx);
    }
    if let Some(throwable) = pending {
        record_jni_pending_exception(jit_ctx, vm_ctx, throwable);
    }
}

#[cold]
#[inline(never)]
fn record_jni_pending_exception(
    jit_ctx: &mut FastJitContext,
    vm_ctx: &mut FastVmContext<'_>,
    throwable: ristretto_classloader::Value,
) {
    let bci = if jit_ctx.shadow_frame_top.is_null() {
        0
    } else {
        // SAFETY: `shadow_frame_top` points to the caller's live `FastShadowFrame`.
        unsafe { (*jit_ctx.shadow_frame_top.cast::<FastShadowFrame>()).current_bci as i32 }
    };
    record_error(jit_ctx, vm_ctx, bci, crate::Error::Throwable(throwable));
}

#[cfg(test)]
mod tests {
    use crate::Result;
    use crate::java_object::JavaObject;
    use crate::jni::types::{
        JNIEnv, jboolean, jbyte, jchar, jclass, jdouble, jfloat, jint, jlong, jshort,
    };
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
    };
    use ristretto_classloader::{Class, Value};
    use std::ffi::c_char;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DIRECT_CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
    const MIX_DESC: &str = "(ZBSCIJFD)J";
    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
    const MIX_DESC: &str = "(ZBSCIJ)J";

    #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
    unsafe extern "system" fn native_mix_v1(
        env: *mut JNIEnv,
        clazz: jclass,
        flag: jboolean,
        byte_val: jbyte,
        short_val: jshort,
        char_val: jchar,
        int_val: jint,
        long_val: jlong,
        float_val: jfloat,
        double_val: jdouble,
    ) -> jlong {
        assert!(!env.is_null());
        assert!(!clazz.is_null());
        DIRECT_CALL_COUNT.fetch_add(1, Ordering::Relaxed);
        i64::from(flag)
            + i64::from(byte_val)
            + i64::from(short_val)
            + i64::from(char_val)
            + i64::from(int_val)
            + long_val
            + (float_val as i64)
            + (double_val as i64)
    }

    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
    unsafe extern "system" fn native_mix_v1(
        env: *mut JNIEnv,
        clazz: jclass,
        flag: jboolean,
        byte_val: jbyte,
        short_val: jshort,
        char_val: jchar,
        int_val: jint,
        long_val: jlong,
    ) -> jlong {
        assert!(!env.is_null());
        assert!(!clazz.is_null());
        DIRECT_CALL_COUNT.fetch_add(1, Ordering::Relaxed);
        i64::from(flag)
            + i64::from(byte_val)
            + i64::from(short_val)
            + i64::from(char_val)
            + i64::from(int_val)
            + long_val
    }

    #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
    unsafe extern "system" fn native_mix_v2(
        _env: *mut JNIEnv,
        _clazz: jclass,
        _flag: jboolean,
        _byte_val: jbyte,
        _short_val: jshort,
        _char_val: jchar,
        _int_val: jint,
        long_val: jlong,
        _float_val: jfloat,
        _double_val: jdouble,
    ) -> jlong {
        long_val.wrapping_mul(1000)
    }

    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
    unsafe extern "system" fn native_mix_v2(
        _env: *mut JNIEnv,
        _clazz: jclass,
        _flag: jboolean,
        _byte_val: jbyte,
        _short_val: jshort,
        _char_val: jchar,
        _int_val: jint,
        long_val: jlong,
    ) -> jlong {
        long_val.wrapping_mul(1000)
    }

    unsafe extern "system" fn native_fp_mix(
        _env: *mut JNIEnv,
        _clazz: jclass,
        float_val: jfloat,
        double_val: jdouble,
    ) -> jdouble {
        f64::from(float_val) + double_val
    }

    unsafe extern "system" fn native_throw_iae(env: *mut JNIEnv, _clazz: jclass) -> jint {
        // SAFETY: `env` is a valid `JNIEnv*` passed by the direct JNI stub.
        unsafe {
            let vtable = *env;
            let cls_name = c"java/lang/IllegalArgumentException";
            let msg = c"boom from direct jni";
            let exc_cls = ((*vtable).find_class)(env, cls_name.as_ptr().cast::<c_char>());
            assert!(!exc_cls.is_null());
            let rc = ((*vtable).throw_new)(env, exc_cls, msg.as_ptr().cast::<c_char>());
            assert_eq!(rc, 0);
        }
        0
    }

    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end test synthesizes classfile, exercises all 8 primitive JNI types, re-registers native, and checks exception propagation"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_jni_stub_executes_all_primitives_invalidates_and_propagates_exceptions()
    -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("DirectJniTest")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let mix_name = cp.add_utf8("mix")?;
        let mix_desc = cp.add_utf8(MIX_DESC)?;
        let mix_ref = cp.add_method_ref(this_cls, "mix", MIX_DESC)?;
        let fp_mix_name = cp.add_utf8("fpMix")?;
        let fp_mix_desc = cp.add_utf8("(FD)D")?;
        let throw_name = cp.add_utf8("throwNative")?;
        let throw_desc = cp.add_utf8("()I")?;
        let throw_ref = cp.add_method_ref(this_cls, "throwNative", "()I")?;
        let call_mix_name = cp.add_utf8("callMix")?;
        let call_mix_desc = cp.add_utf8("(J)J")?;
        let call_throw_name = cp.add_utf8("callThrow")?;
        let call_throw_desc = cp.add_utf8("()I")?;
        let code_utf8 = cp.add_utf8("Code")?;
        #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
        let f_const = cp.add_float(11.0)?;
        #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
        let d_const = cp.add_double(13.0)?;

        // Call `mix` twice back-to-back inside a single compiled Java frame so the 1st call pins
        // `FastJniPin` and the 2nd call runs the 100% inline lock-free CAS detach/reattach path.
        let mut call_mix_code = vec![
            Instruction::Iconst_1,    // z = true (1)
            Instruction::Bipush(-2),  // b = -2
            Instruction::Sipush(300), // s = 300
            Instruction::Sipush(40),  // c = 40
            Instruction::Bipush(50),  // i = 50
            Instruction::Lload_0,     // j = arg0
        ];
        #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
        call_mix_code.extend([
            Instruction::Ldc(u8::try_from(f_const)?),
            Instruction::Ldc2_w(d_const),
        ]);
        call_mix_code.extend([
            Instruction::Invokestatic(mix_ref),
            Instruction::Pop2,
            Instruction::Iconst_1, // 2nd back-to-back direct JNI call (inline fast path!)
            Instruction::Bipush(-2),
            Instruction::Sipush(300),
            Instruction::Sipush(40),
            Instruction::Bipush(50),
            Instruction::Lload_0,
        ]);
        #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
        call_mix_code.extend([
            Instruction::Ldc(u8::try_from(f_const)?),
            Instruction::Ldc2_w(d_const),
        ]);
        call_mix_code.extend([Instruction::Invokestatic(mix_ref), Instruction::Lreturn]);
        // Prime `FastJniPin` via `mix`, then invoke `throwNative` via the inline fast path so
        // `ThrowNew` exercises `jit_fast_jni_inline_exit_slow`!
        let mut call_throw_code = vec![
            Instruction::Iconst_0,
            Instruction::Iconst_0,
            Instruction::Iconst_0,
            Instruction::Iconst_0,
            Instruction::Iconst_0,
            Instruction::Lconst_0,
        ];
        #[cfg(not(all(target_arch = "mips", target_endian = "little", target_os = "linux")))]
        call_throw_code.extend([Instruction::Fconst_0, Instruction::Dconst_0]);
        call_throw_code.extend([
            Instruction::Invokestatic(mix_ref),
            Instruction::Pop2,
            Instruction::Invokestatic(throw_ref),
            Instruction::Ireturn,
        ]);

        let cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::NATIVE,
                    name_index: mix_name,
                    descriptor_index: mix_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::NATIVE,
                    name_index: fp_mix_name,
                    descriptor_index: fp_mix_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::NATIVE,
                    name_index: throw_name,
                    descriptor_index: throw_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: call_mix_name,
                    descriptor_index: call_mix_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_utf8,
                        max_stack: 16,
                        max_locals: 4,
                        code: call_mix_code,
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: call_throw_name,
                    descriptor_index: call_throw_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_utf8,
                        max_stack: 16,
                        max_locals: 2,
                        code: call_throw_code,
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
            ],
            ..Default::default()
        };

        let class = Class::from(None, cf)?;
        thread.register_class(class.clone()).await?;

        let compiler = vm.compiler().expect("JIT compiler enabled");
        vm.jni_runtime().register_native(
            &class,
            "mix".to_owned(),
            MIX_DESC.to_owned(),
            native_mix_v1 as *const () as usize,
        );
        vm.jni_runtime().register_native(
            &class,
            "fpMix".to_owned(),
            "(FD)D".to_owned(),
            native_fp_mix as *const () as usize,
        );
        vm.jni_runtime().register_native(
            &class,
            "throwNative".to_owned(),
            "()I".to_owned(),
            native_throw_iae as *const () as usize,
        );

        // Float/double static JNI must always compile (direct on 64-bit, JniSync fallback on MIPS32).
        let fp_mix_m = class.try_get_method("fpMix", "(FD)D")?;
        let mirror = Some(class.to_object(&thread).await?);
        assert!(matches!(mirror, Some(Value::Object(Some(_)))));
        assert!(
            compiler
                .compile_jni_trampoline(
                    &vm,
                    &thread,
                    &class,
                    &fp_mix_m,
                    native_fp_mix as *const () as usize,
                    mirror,
                    vm.jni_runtime().native_cache_epoch(),
                )
                .is_some(),
            "compile_jni_trampoline must succeed (or fall back to JniSync) for float/double JNI"
        );

        let call_mix_m = class.try_get_method("callMix", "(J)J")?;
        let call_throw_m = class.try_get_method("callThrow", "()I")?;
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &class, &call_mix_m)
            .await
            .expect("callMix compiled");
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &class, &call_throw_m)
            .await
            .expect("callThrow compiled");

        // Warm up twice: 1st call populates `CallIc::DIRECT_FAST` with direct C-ABI JNI stub;
        // 2nd+ calls jump straight into native machine code without touching `jit_fast_invoke_slow`.
        let expected_base: i64 = if cfg!(all(
            target_arch = "mips",
            target_endian = "little",
            target_os = "linux"
        )) {
            // 1 - 2 + 300 + 40 + 50 + 100 = 489
            489
        } else {
            // 1 - 2 + 300 + 40 + 50 + 100 + 11 + 13 = 513
            513
        };
        let before = DIRECT_CALL_COUNT.load(Ordering::Relaxed);
        for k in 0..8i64 {
            let res = thread
                .execute(&class, &call_mix_m, &[Value::Long(100 + k)])
                .await?;
            assert_eq!(res, Some(Value::Long(expected_base + k)));
        }
        assert!(DIRECT_CALL_COUNT.load(Ordering::Relaxed) >= before + 16);

        // Re-register native binding: must invalidate the compiled direct stub and caller CallIc!
        vm.jni_runtime().register_native(
            &class,
            "mix".to_owned(),
            MIX_DESC.to_owned(),
            native_mix_v2 as *const () as usize,
        );
        let res2 = thread
            .execute(&class, &call_mix_m, &[Value::Long(7)])
            .await?;
        assert_eq!(res2, Some(Value::Long(7000)));

        // Exception thrown via `JNIEnv::ThrowNew` propagates as Java Throwable!
        let err = thread
            .execute(&class, &call_throw_m, &[] as &[Value])
            .await
            .expect_err("expected IllegalArgumentException");
        let msg = format!("{err}");
        assert!(
            msg.contains("IllegalArgumentException") || msg.contains("Throwable"),
            "unexpected error: {msg}"
        );
        Ok(())
    }

    unsafe extern "system" fn native_instance_add(
        _env: *mut JNIEnv,
        _this: crate::jni::types::jobject,
        a: i32,
        b: i32,
    ) -> i32 {
        a + b
    }

    unsafe extern "system" fn native_echo_obj(
        _env: *mut JNIEnv,
        _cls: crate::jni::types::jobject,
        obj: crate::jni::types::jobject,
    ) -> crate::jni::types::jobject {
        obj
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises FullGuard re-entrant JNI enter/exit, thin-lock inflation, pending exception, JniSync trampoline, and synchronized native gate"
    )]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn jni_bridge_full_guard_reentry_thin_lock_and_sync_trampoline() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("JniBridgeFullGuardTest")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let obj_init = cp.add_method_ref(super_cls, "<init>", "()V")?;
        let init_name = cp.add_utf8("<init>")?;
        let init_desc = cp.add_utf8("()V")?;
        let mix_name = cp.add_utf8("mix")?;
        let mix_desc = cp.add_utf8(MIX_DESC)?;
        let mix_ref = cp.add_method_ref(this_cls, "mix", MIX_DESC)?;
        let throw_name = cp.add_utf8("throwNative")?;
        let throw_desc = cp.add_utf8("()I")?;
        let throw_ref = cp.add_method_ref(this_cls, "throwNative", "()I")?;
        let inst_add_name = cp.add_utf8("instAdd")?;
        let inst_add_desc = cp.add_utf8("(II)I")?;
        let inst_add_ref = cp.add_method_ref(this_cls, "instAdd", "(II)I")?;
        let echo_name = cp.add_utf8("echo")?;
        let echo_desc = cp.add_utf8("(Ljava/lang/Object;)Ljava/lang/Object;")?;
        let echo_ref =
            cp.add_method_ref(this_cls, "echo", "(Ljava/lang/Object;)Ljava/lang/Object;")?;
        let sync_nat_name = cp.add_utf8("syncNative")?;
        let sync_nat_desc = cp.add_utf8("()I")?;
        let call_sync_lock_name = cp.add_utf8("callWithThinLock")?;
        let call_sync_lock_desc = cp.add_utf8("(Ljava/lang/Object;J)J")?;
        let call_throw_only_name = cp.add_utf8("callThrowOnly")?;
        let call_throw_only_desc = cp.add_utf8("()I")?;
        let call_inst_name = cp.add_utf8("callInstAndEcho")?;
        let call_inst_desc = cp.add_utf8("(Ljava/lang/Object;)I")?;
        let code_utf8 = cp.add_utf8("Code")?;

        let cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: init_name,
                    descriptor_index: init_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_utf8,
                        max_stack: 1,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokespecial(obj_init),
                            Instruction::Return,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::NATIVE,
                    name_index: mix_name,
                    descriptor_index: mix_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::NATIVE,
                    name_index: throw_name,
                    descriptor_index: throw_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
                    name_index: inst_add_name,
                    descriptor_index: inst_add_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::NATIVE,
                    name_index: echo_name,
                    descriptor_index: echo_desc,
                    attributes: vec![],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC
                        | MethodAccessFlags::STATIC
                        | MethodAccessFlags::SYNCHRONIZED
                        | MethodAccessFlags::NATIVE,
                    name_index: sync_nat_name,
                    descriptor_index: sync_nat_desc,
                    attributes: vec![],
                },
                // Holds a thin lock on arg0 while invoking direct JNI `mix`!
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: call_sync_lock_name,
                    descriptor_index: call_sync_lock_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_utf8,
                        max_stack: 16,
                        max_locals: 5,
                        code: {
                            let mut code = vec![
                                Instruction::Aload_0,
                                Instruction::Monitorenter,
                                Instruction::Iconst_1,
                                Instruction::Iconst_0,
                                Instruction::Iconst_0,
                                Instruction::Iconst_0,
                                Instruction::Iconst_0,
                                Instruction::Lload_1,
                            ];
                            #[cfg(not(all(
                                target_arch = "mips",
                                target_endian = "little",
                                target_os = "linux"
                            )))]
                            code.extend([Instruction::Fconst_0, Instruction::Dconst_0]);
                            code.extend([
                                Instruction::Invokestatic(mix_ref),
                                Instruction::Lstore_3,
                                Instruction::Aload_0,
                                Instruction::Monitorexit,
                                Instruction::Lload_3,
                                Instruction::Lreturn,
                            ]);
                            code
                        },
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: call_throw_only_name,
                    descriptor_index: call_throw_only_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_utf8,
                        max_stack: 4,
                        max_locals: 1,
                        code: vec![Instruction::Invokestatic(throw_ref), Instruction::Ireturn],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: call_inst_name,
                    descriptor_index: call_inst_desc,
                    attributes: vec![Attribute::Code {
                        name_index: code_utf8,
                        max_stack: 4,
                        max_locals: 2,
                        code: vec![
                            Instruction::Aload_1,
                            Instruction::Invokestatic(echo_ref),
                            Instruction::Pop,
                            Instruction::Aload_0,
                            Instruction::Bipush(17),
                            Instruction::Bipush(25),
                            Instruction::Invokevirtual(inst_add_ref),
                            Instruction::Ireturn,
                        ],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
            ],
            ..Default::default()
        };

        let class = Class::from(None, cf)?;
        thread.register_class(class.clone()).await?;
        let compiler = vm.compiler().expect("JIT compiler enabled");
        let rt = vm.jni_runtime();
        rt.register_native(
            &class,
            "mix".to_owned(),
            MIX_DESC.to_owned(),
            native_mix_v1 as *const () as usize,
        );
        rt.register_native(
            &class,
            "throwNative".to_owned(),
            "()I".to_owned(),
            native_throw_iae as *const () as usize,
        );
        rt.register_native(
            &class,
            "instAdd".to_owned(),
            "(II)I".to_owned(),
            native_instance_add as *const () as usize,
        );
        rt.register_native(
            &class,
            "echo".to_owned(),
            "(Ljava/lang/Object;)Ljava/lang/Object;".to_owned(),
            native_echo_obj as *const () as usize,
        );
        rt.register_native(
            &class,
            "syncNative".to_owned(),
            "()I".to_owned(),
            native_throw_iae as *const () as usize,
        );

        let lock_m = class.try_get_method("callWithThinLock", "(Ljava/lang/Object;J)J")?;
        let throw_only_m = class.try_get_method("callThrowOnly", "()I")?;
        let inst_call_m = class.try_get_method("callInstAndEcho", "(Ljava/lang/Object;)I")?;
        let sync_nat_m = class.try_get_method("syncNative", "()I")?;

        // Synchronized native method returns None from `compile_jni_trampoline`.
        assert!(
            compiler
                .compile_jni_trampoline(
                    &vm,
                    &thread,
                    &class,
                    &sync_nat_m,
                    native_throw_iae as *const () as usize,
                    None,
                    0,
                )
                .is_none()
        );

        let _ = compiler
            .compile_fast_eager(&vm, &thread, &class, &lock_m)
            .await
            .expect("lock_m compiled");
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &class, &throw_only_m)
            .await
            .expect("throw_only_m compiled");
        let _ = compiler
            .compile_fast_eager(&vm, &thread, &class, &inst_call_m)
            .await
            .expect("inst_call_m compiled");

        let obj_cls = thread.class("java/lang/Object").await?;
        let lock_obj = Value::from_object(
            vm.garbage_collector(),
            ristretto_classloader::Object::new(obj_cls)?,
        );

        // 1. Call direct JNI while holding a thin lock -> inflates thin lock inside `jit_fast_jni_enter`.
        let r1 = thread
            .execute(&class, &lock_m, &[lock_obj.clone(), Value::Long(10)])
            .await?;
        assert_eq!(r1, Some(Value::Long(11)));

        // 2. Re-entrant direct JNI (outer `enter_native_call` holds `native_call_depth = 1`) ->
        //    forces `EnterPlan::FullGuard` in `jit_fast_jni_enter` & `jit_fast_jni_exit`,
        //    both for normal return AND for pending exception!
        {
            let _outer_guard = rt.enter_native_call(thread.clone());
            let r2 = thread
                .execute(&class, &lock_m, &[lock_obj.clone(), Value::Long(20)])
                .await?;
            assert_eq!(r2, Some(Value::Long(21)));

            let err = thread
                .execute(&class, &throw_only_m, &[] as &[Value])
                .await
                .expect_err("expected IAE via FullGuard");
            assert!(format!("{err}").contains("IllegalArgumentException"));
        }

        // 3. Instance native + Object-returning static native -> compiles & executes
        //    `SyncTrampolineIntrinsic::JniSync` in `compile_jni_trampoline` and
        //    `dispatch_trampoline_intrinsic` (execution requires FFM raw downcall support).
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        {
            let inst = thread.object(class.name(), "", &[] as &[Value]).await?;
            for _ in 0..4 {
                let sum = thread
                    .execute(&class, &inst_call_m, &[inst.clone(), lock_obj.clone()])
                    .await?;
                assert_eq!(sum, Some(Value::Int(42)));
            }
        }

        Ok(())
    }
}
