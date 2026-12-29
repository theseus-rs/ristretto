//! JNI native method resolution, ABI argument marshalling, and invocation via the shared
//! `naked_asm!` downcall trampoline.

use super::mangling::candidate_symbol_names;
use super::state::NativeCallEnvGuard;
use crate::JavaError::UnsatisfiedLinkError;
use crate::java_object::JavaObject;
use crate::{Error, Result, Thread, VM};
use ristretto_classfile::{BaseType, FieldType};
use ristretto_classloader::{Class, Method, Value};
use ristretto_intrinsics::native_library::{DowncallFrame, invoke_raw_downcall, libraries};
use ristretto_types::Thread as _;
use std::sync::Arc;

/// Marshalled JNI argument with its C ABI classification.
#[derive(Clone, Copy, Debug)]
enum JniArg {
    /// 64-bit pointer (`JNIEnv*`, `jclass`, `jobject`).
    Ptr(u64),
    /// 1-byte unsigned (`jboolean`).
    Bool(u8),
    /// 1-byte signed (`jbyte`).
    Byte(i8),
    /// 2-byte unsigned (`jchar`).
    Char(u16),
    /// 2-byte signed (`jshort`).
    Short(i16),
    /// 4-byte signed (`jint`).
    Int(i32),
    /// 8-byte signed (`jlong`).
    Long(i64),
    /// 4-byte float (`jfloat`).
    Float(f32),
    /// 8-byte double (`jdouble`).
    Double(f64),
}

impl JniArg {
    #[inline]
    fn is_fp(self) -> bool {
        matches!(self, Self::Float(_) | Self::Double(_))
    }

    #[inline]
    #[expect(
        clippy::cast_sign_loss,
        reason = "JNI register word representation preserves bit pattern"
    )]
    fn as_gpr_word(self) -> u64 {
        match self {
            Self::Ptr(v) => v,
            Self::Bool(v) => u64::from(v),
            Self::Byte(v) => i64::from(v) as u64,
            Self::Char(v) => u64::from(v),
            Self::Short(v) => i64::from(v) as u64,
            Self::Int(v) => i64::from(v) as u64,
            Self::Long(v) => v as u64,
            Self::Float(v) => u64::from(v.to_bits()),
            Self::Double(v) => v.to_bits(),
        }
    }

    #[inline]
    fn as_vec16(self) -> [u8; 16] {
        let mut reg = [0u8; 16];
        match self {
            Self::Float(v) => reg[..4].copy_from_slice(&v.to_ne_bytes()),
            Self::Double(v) => reg[..8].copy_from_slice(&v.to_ne_bytes()),
            _ => reg[..8].copy_from_slice(&self.as_gpr_word().to_ne_bytes()),
        }
        reg
    }

    /// Natural size and alignment for Apple Silicon (`aarch64-apple-darwin`) packed stack arguments.
    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    #[inline]
    fn apple_stack_bytes(self) -> (usize, [u8; 8]) {
        let mut buf = [0u8; 8];
        match self {
            Self::Bool(v) => {
                buf[0] = v;
                (1, buf)
            }
            Self::Byte(v) => {
                buf[0] = v.cast_unsigned();
                (1, buf)
            }
            Self::Char(v) => {
                buf[..2].copy_from_slice(&v.to_ne_bytes());
                (2, buf)
            }
            Self::Short(v) => {
                buf[..2].copy_from_slice(&v.to_ne_bytes());
                (2, buf)
            }
            Self::Int(v) => {
                buf[..4].copy_from_slice(&v.to_ne_bytes());
                (4, buf)
            }
            Self::Float(v) => {
                buf[..4].copy_from_slice(&v.to_ne_bytes());
                (4, buf)
            }
            Self::Long(v) => {
                buf.copy_from_slice(&v.to_ne_bytes());
                (8, buf)
            }
            Self::Double(v) => {
                buf.copy_from_slice(&v.to_ne_bytes());
                (8, buf)
            }
            Self::Ptr(v) => {
                buf.copy_from_slice(&v.to_ne_bytes());
                (8, buf)
            }
        }
    }
}

/// Extracts the defining `ClassLoader` identity (`0` for bootstrap/null loader, object identity
/// for a specific Java `ClassLoader` instance) for `class` so JNI symbol lookup honors `ClassLoader`
/// isolation per JNI Specification §2 & §5 without failing open to wildcard lookup on mirror error.
async fn defining_loader_id(thread: &Arc<Thread>, class: &Arc<Class>) -> Result<u64> {
    let mirror = match class.object() {
        Ok(Some(mirror)) => mirror,
        _ => class.to_object(thread.as_ref()).await?,
    };
    let obj = mirror.as_object_ref()?;
    match obj.value("classLoader")? {
        Value::Object(Some(loader_gc)) => Ok(loader_gc.identity().to_i64().cast_unsigned()),
        // Bootstrap loader (`null`).
        _ => Ok(0),
    }
}

/// Resolves a JNI native method function pointer (first checking `RegisterNatives`, then loaded
/// dynamic and static native libraries scoped to `class`'s defining class loader using short and
/// overloaded long JNI symbol names).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by JNI dispatch unit tests")
)]
pub(crate) fn resolve_jni_symbol(
    vm: &VM,
    class: &Arc<Class>,
    method: &Method,
    loader_id: Option<u64>,
) -> Option<usize> {
    resolve_jni_symbol_with_handle(vm, class, method, loader_id).map(|(_, addr)| addr)
}

/// Resolves a JNI native method `(library_handle, fn_ptr)` (`library_handle == 0` when bound via
/// `RegisterNatives`).
fn resolve_jni_symbol_with_handle(
    vm: &VM,
    class: &Arc<Class>,
    method: &Method,
    loader_id: Option<u64>,
) -> Option<(i64, usize)> {
    if let Some(fn_ptr) =
        vm.jni_runtime()
            .find_registered_native(class, method.name(), method.descriptor())
    {
        return Some((0, fn_ptr));
    }

    let libs = libraries(vm).ok()?;
    let candidates = candidate_symbol_names(class.name(), method.name(), method.descriptor());
    let (handle, address) = libs.resolve_for_loader(loader_id, &candidates)?;
    Some((handle, usize::try_from(address).ok()?))
}

/// Resolves (and caches) the native C function pointer for `(class, method)`.
///
/// # Errors
/// Returns `UnsatisfiedLinkError` if no native symbol is bound.
pub(crate) async fn resolve_jni_target(
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    method: &Arc<Method>,
) -> Result<usize> {
    let runtime = vm.jni_runtime();
    if let Some(cached) = runtime.find_cached_native(class, method) {
        return Ok(cached);
    }
    let epoch = runtime.native_cache_epoch();
    let resolved = if let Some(fn_ptr) =
        runtime.find_registered_native(class, method.name(), method.descriptor())
    {
        Some((0i64, fn_ptr))
    } else {
        let loader_id = Some(defining_loader_id(thread, class).await?);
        let libs = libraries(vm.as_ref()).ok();
        let candidates = candidate_symbol_names(class.name(), method.name(), method.descriptor());
        // Detach from GC safepoints around dynamic-linker `dlsym` traversal so cold lookups
        // across large native library dependency graphs (e.g. macOS dyld / LWJGL / OpenGL)
        // never stall concurrent GC or bias-revocation handshakes.
        let mut found = None;
        thread.detach_gc_scope(&mut || {
            if let Some(libs) = &libs
                && let Some((handle, address)) = libs.resolve_for_loader(loader_id, &candidates)
                && let Ok(addr) = usize::try_from(address)
            {
                found = Some((handle, addr));
            }
        });
        found
    };
    let Some((lib_handle, addr)) = resolved else {
        return Err(UnsatisfiedLinkError(
            [
                "'",
                class.name(),
                ".",
                method.name(),
                method.descriptor(),
                "'",
            ]
            .concat(),
        )
        .into());
    };
    runtime.cache_resolved_native(epoch, class, method, addr, lib_handle);
    Ok(addr)
}

struct ActiveNativeRestore<'a> {
    env: &'a super::state::JniEnvBox,
    prev_cls: usize,
    prev_method: usize,
}

impl Drop for ActiveNativeRestore<'_> {
    fn drop(&mut self) {
        self.env
            .active_native_class
            .store(self.prev_cls, std::sync::atomic::Ordering::Release);
        self.env
            .active_native_method
            .store(self.prev_method, std::sync::atomic::Ordering::Release);
    }
}

/// Synchronously marshals and invokes an already-resolved JNI native function pointer
/// (`target_addr`) with `class_or_this` (the class mirror for static methods or receiver for
/// instance methods) and Java `parameters`.
///
/// Shared by both `invoke_jni_native_method` and Fast-JIT `JniSync` trampolines.
///
/// # Errors
/// Propagates any Java exception left pending on `JNIEnv` when the native function returns.
pub(crate) fn invoke_jni_resolved_sync(
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    method: &Arc<Method>,
    target_addr: usize,
    class_or_this: &Value,
    parameters: &[Value],
) -> Result<Option<Value>> {
    let runtime = vm.jni_runtime();
    let env_guard = runtime.enter_native_call(Arc::clone(thread));
    let env_box = env_guard.env_box();
    let prev_cls = env_box.active_native_class.swap(
        Arc::as_ptr(class) as usize,
        std::sync::atomic::Ordering::AcqRel,
    );
    let prev_method = env_box.active_native_method.swap(
        Arc::as_ptr(method) as usize,
        std::sync::atomic::Ordering::AcqRel,
    );
    let active_restore = ActiveNativeRestore {
        env: env_box,
        prev_cls,
        prev_method,
    };

    let method_params = method.parameters();
    let total_args = 2 + method_params.len();
    let env_arg = JniArg::Ptr(env_guard.env_ptr().expose_provenance() as u64);
    let second_ref = env_box.new_local_ref(class_or_this);
    let second_arg = JniArg::Ptr(second_ref.addr() as u64);
    let param_offset = usize::from(!method.is_static());

    let (mut frame, _stack_buf) = if total_args <= 16 {
        let mut inline_args = [JniArg::Ptr(0); 16];
        inline_args[0] = env_arg;
        inline_args[1] = second_arg;
        for (idx, param_type) in method_params.iter().enumerate() {
            let value = parameters
                .get(param_offset + idx)
                .cloned()
                .unwrap_or_else(Value::null);
            if let Some(slot) = inline_args.get_mut(2 + idx) {
                *slot = marshal_arg(&env_guard, param_type, &value)?;
            }
        }
        build_downcall_frame(
            target_addr as u64,
            inline_args.get(..total_args).unwrap_or(&inline_args),
        )
    } else {
        let mut args = Vec::with_capacity(total_args);
        args.push(env_arg);
        args.push(second_arg);
        for (idx, param_type) in method_params.iter().enumerate() {
            let value = parameters
                .get(param_offset + idx)
                .cloned()
                .unwrap_or_else(Value::null);
            args.push(marshal_arg(&env_guard, param_type, &value)?);
        }
        build_downcall_frame(target_addr as u64, &args)
    };
    invoke_raw_downcall(thread, &mut frame, true, 0, 0)?;

    // Check pending exception first: per JNI spec, if a native method returns with a pending
    // exception, the return value is ignored and the exception is thrown to the Java caller.
    if let Some(throwable) = env_box.take_pending_exception() {
        return Err(Error::Throwable(throwable));
    }

    // Decode return value BEFORE dropping `env_guard` so a returned local reference is converted
    // into a GC-rooted `Value` before the native call's local reference frame is popped.
    let result = decode_return(&env_guard, method.return_type(), &frame);
    drop(active_restore);
    drop(env_guard);
    Ok(result)
}

/// Resolves and invokes a JNI native method for `(class, method)` with Java `parameters`.
///
/// # Errors
/// Returns `UnsatisfiedLinkError` if no native symbol is bound, or propagates any Java exception
/// left pending on `JNIEnv` when the native function returns.
pub(crate) async fn invoke_jni_native_method(
    vm: &Arc<VM>,
    thread: &Arc<Thread>,
    class: &Arc<Class>,
    method: &Arc<Method>,
    parameters: &[Value],
) -> Result<Option<Value>> {
    let target_addr = resolve_jni_target(vm, thread, class, method).await?;

    // For static native methods, obtain the class mirror before entering the native frame.
    let class_or_this = if method.is_static() {
        match class.object()? {
            Some(mirror) => mirror,
            None => class.to_object(thread.as_ref()).await?,
        }
    } else {
        parameters.first().cloned().unwrap_or_else(Value::null)
    };

    invoke_jni_resolved_sync(
        vm,
        thread,
        class,
        method,
        target_addr,
        &class_or_this,
        parameters,
    )
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "JVM stack ints narrow to JNI byte/char/short/boolean"
)]
fn marshal_arg(
    env_guard: &NativeCallEnvGuard,
    param_type: &FieldType,
    value: &Value,
) -> Result<JniArg> {
    match param_type {
        FieldType::Base(BaseType::Boolean) => Ok(JniArg::Bool(u8::from(value.as_i32()? != 0))),
        FieldType::Base(BaseType::Byte) => Ok(JniArg::Byte(value.as_i32()? as i8)),
        FieldType::Base(BaseType::Char) => Ok(JniArg::Char(value.as_i32()?.cast_unsigned() as u16)),
        FieldType::Base(BaseType::Short) => Ok(JniArg::Short(value.as_i32()? as i16)),
        FieldType::Base(BaseType::Int) => Ok(JniArg::Int(value.as_i32()?)),
        FieldType::Base(BaseType::Long) => Ok(JniArg::Long(value.as_i64()?)),
        FieldType::Base(BaseType::Float) => Ok(JniArg::Float(value.as_f32()?)),
        FieldType::Base(BaseType::Double) => Ok(JniArg::Double(value.as_f64()?)),
        FieldType::Object(_) | FieldType::Array(_) => {
            let handle = env_guard.env_box().new_local_ref(value);
            Ok(JniArg::Ptr(handle.addr() as u64))
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "JNI C return register decoding to JVM value types"
)]
fn decode_return(
    env_guard: &NativeCallEnvGuard,
    return_type: Option<&FieldType>,
    frame: &DowncallFrame,
) -> Option<Value> {
    let return_type = return_type?;
    let word = frame.gpr_out[0];
    match return_type {
        FieldType::Base(BaseType::Boolean) => Some(Value::Int(i32::from((word & 0xFF) != 0))),
        FieldType::Base(BaseType::Byte) => Some(Value::Int(i32::from((word as u8).cast_signed()))),
        FieldType::Base(BaseType::Char) => Some(Value::Int(i32::from(word as u16))),
        FieldType::Base(BaseType::Short) => {
            Some(Value::Int(i32::from((word as u16).cast_signed())))
        }
        FieldType::Base(BaseType::Int) => Some(Value::Int((word as u32).cast_signed())),
        FieldType::Base(BaseType::Long) => Some(Value::Long(word as i64)),
        FieldType::Base(BaseType::Float) => {
            let reg = frame.vec_out[0];
            let bits = u32::from_ne_bytes([reg[0], reg[1], reg[2], reg[3]]);
            Some(Value::Float(f32::from_bits(bits)))
        }
        FieldType::Base(BaseType::Double) => {
            let reg = frame.vec_out[0];
            let bits = u64::from_ne_bytes([
                reg[0], reg[1], reg[2], reg[3], reg[4], reg[5], reg[6], reg[7],
            ]);
            Some(Value::Double(f64::from_bits(bits)))
        }
        FieldType::Object(_) | FieldType::Array(_) => {
            let handle = std::ptr::without_provenance_mut::<std::ffi::c_void>(word as usize);
            Some(env_guard.env_box().resolve_value(handle))
        }
    }
}

/// Packs `args` into a platform-ABI [`DowncallFrame`] plus backing 16-byte-aligned stack buffer.
#[expect(
    clippy::too_many_lines,
    reason = "contains cfg-selected per-architecture C-ABI argument marshalling"
)]
fn build_downcall_frame(target: u64, args: &[JniArg]) -> (DowncallFrame, Vec<u8>) {
    let mut frame = DowncallFrame {
        target,
        ..DowncallFrame::default()
    };

    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    let stack_buf = {
        // System V AMD64 ABI: 6 GPRs (rdi, rsi, rdx, rcx, r8, r9), 8 XMMs (xmm0..xmm7),
        // overflow arguments pushed in 8-byte slots on the stack.
        let mut gpr_idx = 0usize;
        let mut vec_idx = 0usize;
        let mut stack_words: Vec<u64> = Vec::new();
        for &arg in args {
            if arg.is_fp() {
                if let Some(slot) = frame.vec_in.get_mut(vec_idx) {
                    *slot = arg.as_vec16();
                    vec_idx += 1;
                } else {
                    stack_words.push(arg.as_gpr_word());
                }
            } else if gpr_idx < 6
                && let Some(slot) = frame.gpr_in.get_mut(gpr_idx)
            {
                *slot = arg.as_gpr_word();
                gpr_idx += 1;
            } else {
                stack_words.push(arg.as_gpr_word());
            }
        }
        frame.extra = vec_idx as u64;
        pack_8byte_stack_words(&stack_words, 0)
    };

    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    let stack_buf = {
        // Microsoft x64 ABI: 4 positional register slots (rcx/xmm0, rdx/xmm1, r8/xmm2, r9/xmm3),
        // 32-byte home/shadow space, overflow arguments at offset 32+ in 8-byte slots.
        let mut stack_words: Vec<u64> = Vec::new();
        for (slot, &arg) in args.iter().enumerate() {
            if slot < 4 {
                if arg.is_fp()
                    && let Some(vslot) = frame.vec_in.get_mut(slot)
                {
                    *vslot = arg.as_vec16();
                }
                if let Some(gslot) = frame.gpr_in.get_mut(slot) {
                    *gslot = arg.as_gpr_word();
                }
            } else {
                stack_words.push(arg.as_gpr_word());
            }
        }
        pack_8byte_stack_words(&stack_words, 32)
    };

    #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
    let stack_buf = {
        // Apple AAPCS64: 8 GPRs (x0..x7), 8 SIMD/FP regs (q0..q7),
        // non-variadic stack overflow arguments are packed to their natural alignment.
        let mut gpr_idx = 0usize;
        let mut vec_idx = 0usize;
        let mut stack_bytes: Vec<u8> = Vec::new();
        for &arg in args {
            if arg.is_fp() {
                if let Some(slot) = frame.vec_in.get_mut(vec_idx) {
                    *slot = arg.as_vec16();
                    vec_idx += 1;
                } else {
                    let (size, bytes) = arg.apple_stack_bytes();
                    let pad = (size - (stack_bytes.len() % size)) % size;
                    stack_bytes.resize(stack_bytes.len() + pad, 0);
                    if let Some(slice) = bytes.get(..size) {
                        stack_bytes.extend_from_slice(slice);
                    }
                }
            } else if gpr_idx < 8
                && let Some(slot) = frame.gpr_in.get_mut(gpr_idx)
            {
                *slot = arg.as_gpr_word();
                gpr_idx += 1;
            } else {
                let (size, bytes) = arg.apple_stack_bytes();
                let pad = (size - (stack_bytes.len() % size)) % size;
                stack_bytes.resize(stack_bytes.len() + pad, 0);
                if let Some(slice) = bytes.get(..size) {
                    stack_bytes.extend_from_slice(slice);
                }
            }
        }
        let aligned_len = stack_bytes.len().div_ceil(16) * 16;
        stack_bytes.resize(aligned_len, 0);
        stack_bytes
    };

    #[cfg(all(target_arch = "aarch64", not(target_os = "macos")))]
    let stack_buf = {
        // Standard AAPCS64 (Linux / Windows ARM64): 8 GPRs (x0..x7), 8 FP regs (q0..q7),
        // stack overflow arguments occupy 8-byte slots.
        let mut gpr_idx = 0usize;
        let mut vec_idx = 0usize;
        let mut stack_words: Vec<u64> = Vec::new();
        for &arg in args {
            if arg.is_fp() {
                if let Some(slot) = frame.vec_in.get_mut(vec_idx) {
                    *slot = arg.as_vec16();
                    vec_idx += 1;
                } else {
                    stack_words.push(arg.as_gpr_word());
                }
            } else if gpr_idx < 8
                && let Some(slot) = frame.gpr_in.get_mut(gpr_idx)
            {
                *slot = arg.as_gpr_word();
                gpr_idx += 1;
            } else {
                stack_words.push(arg.as_gpr_word());
            }
        }
        pack_8byte_stack_words(&stack_words, 0)
    };

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let stack_buf: Vec<u8> = {
        let _ = args;
        Vec::new()
    };

    if !stack_buf.is_empty() {
        frame.stack_args_ptr = stack_buf.as_ptr();
        frame.stack_args_len = stack_buf.len();
    }
    (frame, stack_buf)
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", not(target_os = "macos"))
))]
fn pack_8byte_stack_words(words: &[u64], shadow_space: usize) -> Vec<u8> {
    if words.is_empty() && shadow_space == 0 {
        return Vec::new();
    }
    let total = shadow_space + words.len() * 8;
    let aligned = total.div_ceil(16) * 16;
    let mut buf = vec![0u8; aligned];
    for (idx, &word) in words.iter().enumerate() {
        let offset = shadow_space + idx * 8;
        if let Some(dst) = buf.get_mut(offset..offset + 8) {
            dst.copy_from_slice(&word.to_ne_bytes());
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigurationBuilder;
    use crate::jni::types::{
        JNIEnv, jboolean, jbyte, jchar, jdouble, jfloat, jint, jlong, jobject, jshort,
    };
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, JAVA_8, MethodAccessFlags,
    };
    use ristretto_classloader::{ClassPath, ClassPathEntry, Memory, Reference};
    use std::ffi::c_void;

    extern "system" fn native_void(_env: *mut JNIEnv, _cls: jobject) {}
    extern "system" fn native_bool(_env: *mut JNIEnv, _cls: jobject, v: jboolean) -> jboolean {
        v
    }
    extern "system" fn native_byte(_env: *mut JNIEnv, _cls: jobject, v: jbyte) -> jbyte {
        v
    }
    extern "system" fn native_char(_env: *mut JNIEnv, _cls: jobject, v: jchar) -> jchar {
        v
    }
    extern "system" fn native_short(_env: *mut JNIEnv, _cls: jobject, v: jshort) -> jshort {
        v
    }
    extern "system" fn native_int(_env: *mut JNIEnv, _cls: jobject, v: jint) -> jint {
        v + 1
    }
    extern "system" fn native_long(_env: *mut JNIEnv, _cls: jobject, v: jlong) -> jlong {
        v + 1
    }
    extern "system" fn native_float(_env: *mut JNIEnv, _cls: jobject, v: jfloat) -> jfloat {
        v + 0.5
    }
    extern "system" fn native_double(_env: *mut JNIEnv, _cls: jobject, v: jdouble) -> jdouble {
        v + 0.5
    }
    extern "system" fn native_obj(_env: *mut JNIEnv, _cls: jobject, obj: jobject) -> jobject {
        obj
    }

    extern "system" fn native_many_args(
        _env: *mut JNIEnv,
        _cls: jobject,
        a1: jint,
        a2: jint,
        a3: jint,
        a4: jint,
        a5: jint,
        a6: jint,
        a7: jint,
        f1: jdouble,
        f2: jdouble,
        f3: jdouble,
        f4: jdouble,
        f5: jdouble,
        f6: jdouble,
        f7: jdouble,
        f8: jdouble,
        f9: jdouble,
    ) -> jint {
        let sum = a1 + a2 + a3 + a4 + a5 + a6 + a7;
        let fsum = f1 + f2 + f3 + f4 + f5 + f6 + f7 + f8 + f9;
        #[expect(clippy::cast_possible_truncation, reason = "small test integer sum")]
        {
            sum + (fsum as i32)
        }
    }

    #[expect(
        unsafe_code,
        reason = "throws a Java exception via JNIEnv* inside native callback"
    )]
    extern "system" fn native_throw(env: *mut JNIEnv, _this: jobject) -> jint {
        // SAFETY: `env` is a valid `JNIEnv*` passed by the dispatcher.
        unsafe {
            let fns = &*(*env);
            let cls = (fns.find_class)(env, c"java/lang/RuntimeException".as_ptr());
            let _ = (fns.throw_new)(env, cls, c"from_native".as_ptr());
        }
        99
    }

    #[test]
    fn jni_arg_conversions_and_frame_building() {
        let args = [
            JniArg::Ptr(1),
            JniArg::Bool(1),
            JniArg::Byte(-2),
            JniArg::Char(65),
            JniArg::Short(-3),
            JniArg::Int(-4),
            JniArg::Long(-5),
            JniArg::Float(1.25),
            JniArg::Double(2.5),
            JniArg::Double(3.0),
            JniArg::Double(4.0),
            JniArg::Double(5.0),
            JniArg::Double(6.0),
            JniArg::Double(7.0),
            JniArg::Double(8.0),
            JniArg::Double(9.0),
            JniArg::Float(10.0),
            JniArg::Int(11),
        ];
        assert!(JniArg::Float(1.0).is_fp());
        assert!(JniArg::Double(1.0).is_fp());
        assert!(!JniArg::Int(1).is_fp());
        assert_eq!(JniArg::Bool(1).as_gpr_word(), 1);
        assert_eq!(JniArg::Char(65).as_gpr_word(), 65);
        assert_eq!(
            JniArg::Float(1.0).as_gpr_word(),
            u64::from(1.0f32.to_bits())
        );
        assert_eq!(JniArg::Double(1.0).as_gpr_word(), 1.0f64.to_bits());
        assert_eq!(
            JniArg::Int(5).as_vec16().get(..8),
            Some(5u64.to_ne_bytes().as_slice())
        );
        let (frame, stack_buf) = build_downcall_frame(0x1000, &args);
        assert_eq!(frame.target, 0x1000);
        assert_ne!(stack_buf.len(), 0);
        assert_eq!(frame.stack_args_len, stack_buf.len());
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises all JNI native method dispatch return types, stack overflow, caching, and exceptions"
    )]
    #[tokio::test]
    async fn dispatch_all_types_many_args_and_exception_propagation() -> Result<()> {
        let mut cp = ConstantPool::new();
        let this_cls = cp.add_class("DispatchNative")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let super_ctor = cp.add_method_ref(super_cls, "<init>", "()V")?;
        let code_name = cp.add_utf8("Code")?;

        let mut methods = vec![ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: cp.add_utf8("<init>")?,
            descriptor_index: cp.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 1,
                code: vec![
                    Instruction::Aload_0,
                    Instruction::Invokespecial(super_ctor),
                    Instruction::Return,
                ],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        }];

        let static_sigs = [
            ("nVoid", "()V"),
            ("nBool", "(Z)Z"),
            ("nByte", "(B)B"),
            ("nChar", "(C)C"),
            ("nShort", "(S)S"),
            ("nInt", "(I)I"),
            ("nLong", "(J)J"),
            ("nFloat", "(F)F"),
            ("nDouble", "(D)D"),
            ("nObj", "(Ljava/lang/Object;)Ljava/lang/Object;"),
            ("nMany", "(IIIIIIIDDDDDDDDD)I"),
            ("nUnbound", "()V"),
        ];
        for (name, desc) in static_sigs {
            methods.push(ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC
                    | MethodAccessFlags::STATIC
                    | MethodAccessFlags::NATIVE,
                name_index: cp.add_utf8(name)?,
                descriptor_index: cp.add_utf8(desc)?,
                attributes: Vec::new(),
            });
        }
        methods.push(ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
            name_index: cp.add_utf8("nThrow")?,
            descriptor_index: cp.add_utf8("()I")?,
            attributes: Vec::new(),
        });

        let cf = ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            methods,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        let memory = Memory::new("dispatch-test");
        memory.add_class(&bytes).await?;

        let vm = VM::new(
            ConfigurationBuilder::new()
                .class_path(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
                .interpreted(true)
                .build()?,
        )
        .await?;
        let thread = vm.primordial_thread().await?;
        let cls = thread.class("DispatchNative").await?;
        let runtime = vm.jni_runtime();

        let regs: &[(&str, &str, usize)] = &[
            (
                "nVoid",
                "()V",
                (native_void as *const c_void).expose_provenance(),
            ),
            (
                "nBool",
                "(Z)Z",
                (native_bool as *const c_void).expose_provenance(),
            ),
            (
                "nByte",
                "(B)B",
                (native_byte as *const c_void).expose_provenance(),
            ),
            (
                "nChar",
                "(C)C",
                (native_char as *const c_void).expose_provenance(),
            ),
            (
                "nShort",
                "(S)S",
                (native_short as *const c_void).expose_provenance(),
            ),
            (
                "nInt",
                "(I)I",
                (native_int as *const c_void).expose_provenance(),
            ),
            (
                "nLong",
                "(J)J",
                (native_long as *const c_void).expose_provenance(),
            ),
            (
                "nFloat",
                "(F)F",
                (native_float as *const c_void).expose_provenance(),
            ),
            (
                "nDouble",
                "(D)D",
                (native_double as *const c_void).expose_provenance(),
            ),
            (
                "nObj",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
                (native_obj as *const c_void).expose_provenance(),
            ),
            (
                "nMany",
                "(IIIIIIIDDDDDDDDD)I",
                (native_many_args as *const c_void).expose_provenance(),
            ),
            (
                "nThrow",
                "()I",
                (native_throw as *const c_void).expose_provenance(),
            ),
        ];
        for (name, desc, addr) in regs {
            runtime.register_native(&cls, (*name).to_string(), (*desc).to_string(), *addr);
        }

        // Test `resolve_jni_symbol` (registered vs missing).
        let m_int = cls.try_get_method("nInt", "(I)I")?;
        assert!(resolve_jni_symbol(&vm, &cls, &m_int, Some(0)).is_some());
        let m_unbound = cls.try_get_method("nUnbound", "()V")?;
        assert!(resolve_jni_symbol(&vm, &cls, &m_unbound, Some(0)).is_none());
        assert!(
            invoke_jni_native_method(&vm, &thread, &cls, &m_unbound, &[])
                .await
                .is_err()
        );

        // Invoke all static return types + cached second call.
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nVoid", "()V")?,
                &[]
            )
            .await?,
            None
        );
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nBool", "(Z)Z")?,
                &[Value::Int(1)],
            )
            .await?,
            Some(Value::Int(1))
        );
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nByte", "(B)B")?,
                &[Value::Int(-7)],
            )
            .await?,
            Some(Value::Int(-7))
        );
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nChar", "(C)C")?,
                &[Value::Int(66)],
            )
            .await?,
            Some(Value::Int(66))
        );
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nShort", "(S)S")?,
                &[Value::Int(-1234)],
            )
            .await?,
            Some(Value::Int(-1234))
        );
        assert_eq!(
            invoke_jni_native_method(&vm, &thread, &cls, &m_int, &[Value::Int(41)]).await?,
            Some(Value::Int(42))
        );
        // Second call hits the resolved-native cache.
        assert_eq!(
            invoke_jni_native_method(&vm, &thread, &cls, &m_int, &[Value::Int(99)]).await?,
            Some(Value::Int(100))
        );
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nLong", "(J)J")?,
                &[Value::Long(10)],
            )
            .await?,
            Some(Value::Long(11))
        );
        let f_res = invoke_jni_native_method(
            &vm,
            &thread,
            &cls,
            &cls.try_get_method("nFloat", "(F)F")?,
            &[Value::Float(1.0)],
        )
        .await?;
        assert!(matches!(f_res, Some(Value::Float(v)) if v.to_bits() == 1.5f32.to_bits()));
        let d_res = invoke_jni_native_method(
            &vm,
            &thread,
            &cls,
            &cls.try_get_method("nDouble", "(D)D")?,
            &[Value::Double(2.0)],
        )
        .await?;
        assert!(matches!(d_res, Some(Value::Double(v)) if v.to_bits() == 2.5f64.to_bits()));

        let arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![1i32]));
        let obj_res = invoke_jni_native_method(
            &vm,
            &thread,
            &cls,
            &cls.try_get_method("nObj", "(Ljava/lang/Object;)Ljava/lang/Object;")?,
            &[arr],
        )
        .await?;
        assert!(matches!(obj_res, Some(Value::Object(Some(_)))));

        // >16 arguments exercises the Vec overflow branch + stack arg packing.
        let many_params = [
            Value::Int(1),
            Value::Int(2),
            Value::Int(3),
            Value::Int(4),
            Value::Int(5),
            Value::Int(6),
            Value::Int(7),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(1.0),
            Value::Double(2.0),
        ];
        assert_eq!(
            invoke_jni_native_method(
                &vm,
                &thread,
                &cls,
                &cls.try_get_method("nMany", "(IIIIIIIDDDDDDDDD)I")?,
                &many_params,
            )
            .await?,
            Some(Value::Int(38))
        );

        // Instance method throwing a pending JNI exception propagates `Error::Throwable`.
        let inst = thread.object("DispatchNative", "", &[] as &[Value]).await?;
        let throw_res = invoke_jni_native_method(
            &vm,
            &thread,
            &cls,
            &cls.try_get_method("nThrow", "()I")?,
            &[inst],
        )
        .await;
        assert!(matches!(throw_res, Err(Error::Throwable(_))));
        Ok(())
    }
}
