//! `JNINativeInterface_` function implementations (all 236 slots across JNI 1.1 through JNI 24)
//! plus `-Xcheck:jni` validation wrappers.

#![expect(
    unsafe_code,
    reason = "C-ABI JNIEnv function table implementations dereference JNIEnv* and C pointers"
)]

pub(crate) mod arrays;
pub(crate) mod check;
pub(crate) mod exceptions;
pub(crate) mod fields;
pub(crate) mod methods;
pub(crate) mod native_misc;
pub(crate) mod objects;
pub(crate) mod references;
pub(crate) mod reflection;
pub(crate) mod strings;
pub(crate) mod version_class;

pub(crate) use check::CHECKED_JNI_NATIVE_INTERFACE;

use super::state::JniEnvBox;
use super::types::{JNIEnv, JniNativeInterface, jclass};
use crate::instruction::convert_error_to_throwable;
use crate::{Error, JavaError};
use ristretto_classloader::Class;
use ristretto_intrinsics::java::lang::class::{get_class, get_class_no_init};
use ristretto_intrinsics::native_library::block_on_upcall;
use std::ffi::{CStr, c_char};
use std::ptr::null_mut;
use std::sync::Arc;

/// Standard (unchecked) 236-slot `JNINativeInterface_` function table.
pub(crate) static JNI_NATIVE_INTERFACE: JniNativeInterface = JniNativeInterface {
    reserved0: null_mut(),
    reserved1: null_mut(),
    reserved2: null_mut(),
    reserved3: null_mut(),
    get_version: version_class::get_version,
    define_class: version_class::define_class,
    find_class: version_class::find_class,
    from_reflected_method: reflection::from_reflected_method,
    from_reflected_field: reflection::from_reflected_field,
    to_reflected_method: reflection::to_reflected_method,
    get_superclass: version_class::get_superclass,
    is_assignable_from: version_class::is_assignable_from,
    to_reflected_field: reflection::to_reflected_field,
    throw: exceptions::throw,
    throw_new: exceptions::throw_new,
    exception_occurred: exceptions::exception_occurred,
    exception_describe: exceptions::exception_describe,
    exception_clear: exceptions::exception_clear,
    fatal_error: exceptions::fatal_error,
    push_local_frame: references::push_local_frame,
    pop_local_frame: references::pop_local_frame,
    new_global_ref: references::new_global_ref,
    delete_global_ref: references::delete_global_ref,
    delete_local_ref: references::delete_local_ref,
    is_same_object: references::is_same_object,
    new_local_ref: references::new_local_ref,
    ensure_local_capacity: references::ensure_local_capacity,
    alloc_object: objects::alloc_object,
    new_object: objects::new_object,
    new_object_v: objects::new_object_v,
    new_object_a: objects::new_object_a,
    get_object_class: objects::get_object_class,
    is_instance_of: objects::is_instance_of,
    get_method_id: methods::get_method_id,

    call_object_method: methods::call_object_method,
    call_object_method_v: methods::call_object_method_v,
    call_object_method_a: methods::call_object_method_a,
    call_boolean_method: methods::call_boolean_method,
    call_boolean_method_v: methods::call_boolean_method_v,
    call_boolean_method_a: methods::call_boolean_method_a,
    call_byte_method: methods::call_byte_method,
    call_byte_method_v: methods::call_byte_method_v,
    call_byte_method_a: methods::call_byte_method_a,
    call_char_method: methods::call_char_method,
    call_char_method_v: methods::call_char_method_v,
    call_char_method_a: methods::call_char_method_a,
    call_short_method: methods::call_short_method,
    call_short_method_v: methods::call_short_method_v,
    call_short_method_a: methods::call_short_method_a,
    call_int_method: methods::call_int_method,
    call_int_method_v: methods::call_int_method_v,
    call_int_method_a: methods::call_int_method_a,
    call_long_method: methods::call_long_method,
    call_long_method_v: methods::call_long_method_v,
    call_long_method_a: methods::call_long_method_a,
    call_float_method: methods::call_float_method,
    call_float_method_v: methods::call_float_method_v,
    call_float_method_a: methods::call_float_method_a,
    call_double_method: methods::call_double_method,
    call_double_method_v: methods::call_double_method_v,
    call_double_method_a: methods::call_double_method_a,
    call_void_method: methods::call_void_method,
    call_void_method_v: methods::call_void_method_v,
    call_void_method_a: methods::call_void_method_a,

    call_nonvirtual_object_method: methods::call_nonvirtual_object_method,
    call_nonvirtual_object_method_v: methods::call_nonvirtual_object_method_v,
    call_nonvirtual_object_method_a: methods::call_nonvirtual_object_method_a,
    call_nonvirtual_boolean_method: methods::call_nonvirtual_boolean_method,
    call_nonvirtual_boolean_method_v: methods::call_nonvirtual_boolean_method_v,
    call_nonvirtual_boolean_method_a: methods::call_nonvirtual_boolean_method_a,
    call_nonvirtual_byte_method: methods::call_nonvirtual_byte_method,
    call_nonvirtual_byte_method_v: methods::call_nonvirtual_byte_method_v,
    call_nonvirtual_byte_method_a: methods::call_nonvirtual_byte_method_a,
    call_nonvirtual_char_method: methods::call_nonvirtual_char_method,
    call_nonvirtual_char_method_v: methods::call_nonvirtual_char_method_v,
    call_nonvirtual_char_method_a: methods::call_nonvirtual_char_method_a,
    call_nonvirtual_short_method: methods::call_nonvirtual_short_method,
    call_nonvirtual_short_method_v: methods::call_nonvirtual_short_method_v,
    call_nonvirtual_short_method_a: methods::call_nonvirtual_short_method_a,
    call_nonvirtual_int_method: methods::call_nonvirtual_int_method,
    call_nonvirtual_int_method_v: methods::call_nonvirtual_int_method_v,
    call_nonvirtual_int_method_a: methods::call_nonvirtual_int_method_a,
    call_nonvirtual_long_method: methods::call_nonvirtual_long_method,
    call_nonvirtual_long_method_v: methods::call_nonvirtual_long_method_v,
    call_nonvirtual_long_method_a: methods::call_nonvirtual_long_method_a,
    call_nonvirtual_float_method: methods::call_nonvirtual_float_method,
    call_nonvirtual_float_method_v: methods::call_nonvirtual_float_method_v,
    call_nonvirtual_float_method_a: methods::call_nonvirtual_float_method_a,
    call_nonvirtual_double_method: methods::call_nonvirtual_double_method,
    call_nonvirtual_double_method_v: methods::call_nonvirtual_double_method_v,
    call_nonvirtual_double_method_a: methods::call_nonvirtual_double_method_a,
    call_nonvirtual_void_method: methods::call_nonvirtual_void_method,
    call_nonvirtual_void_method_v: methods::call_nonvirtual_void_method_v,
    call_nonvirtual_void_method_a: methods::call_nonvirtual_void_method_a,

    get_field_id: fields::get_field_id,
    get_object_field: fields::get_object_field,
    get_boolean_field: fields::get_boolean_field,
    get_byte_field: fields::get_byte_field,
    get_char_field: fields::get_char_field,
    get_short_field: fields::get_short_field,
    get_int_field: fields::get_int_field,
    get_long_field: fields::get_long_field,
    get_float_field: fields::get_float_field,
    get_double_field: fields::get_double_field,

    set_object_field: fields::set_object_field,
    set_boolean_field: fields::set_boolean_field,
    set_byte_field: fields::set_byte_field,
    set_char_field: fields::set_char_field,
    set_short_field: fields::set_short_field,
    set_int_field: fields::set_int_field,
    set_long_field: fields::set_long_field,
    set_float_field: fields::set_float_field,
    set_double_field: fields::set_double_field,

    get_static_method_id: methods::get_static_method_id,
    call_static_object_method: methods::call_static_object_method,
    call_static_object_method_v: methods::call_static_object_method_v,
    call_static_object_method_a: methods::call_static_object_method_a,
    call_static_boolean_method: methods::call_static_boolean_method,
    call_static_boolean_method_v: methods::call_static_boolean_method_v,
    call_static_boolean_method_a: methods::call_static_boolean_method_a,
    call_static_byte_method: methods::call_static_byte_method,
    call_static_byte_method_v: methods::call_static_byte_method_v,
    call_static_byte_method_a: methods::call_static_byte_method_a,
    call_static_char_method: methods::call_static_char_method,
    call_static_char_method_v: methods::call_static_char_method_v,
    call_static_char_method_a: methods::call_static_char_method_a,
    call_static_short_method: methods::call_static_short_method,
    call_static_short_method_v: methods::call_static_short_method_v,
    call_static_short_method_a: methods::call_static_short_method_a,
    call_static_int_method: methods::call_static_int_method,
    call_static_int_method_v: methods::call_static_int_method_v,
    call_static_int_method_a: methods::call_static_int_method_a,
    call_static_long_method: methods::call_static_long_method,
    call_static_long_method_v: methods::call_static_long_method_v,
    call_static_long_method_a: methods::call_static_long_method_a,
    call_static_float_method: methods::call_static_float_method,
    call_static_float_method_v: methods::call_static_float_method_v,
    call_static_float_method_a: methods::call_static_float_method_a,
    call_static_double_method: methods::call_static_double_method,
    call_static_double_method_v: methods::call_static_double_method_v,
    call_static_double_method_a: methods::call_static_double_method_a,
    call_static_void_method: methods::call_static_void_method,
    call_static_void_method_v: methods::call_static_void_method_v,
    call_static_void_method_a: methods::call_static_void_method_a,

    get_static_field_id: fields::get_static_field_id,
    get_static_object_field: fields::get_static_object_field,
    get_static_boolean_field: fields::get_static_boolean_field,
    get_static_byte_field: fields::get_static_byte_field,
    get_static_char_field: fields::get_static_char_field,
    get_static_short_field: fields::get_static_short_field,
    get_static_int_field: fields::get_static_int_field,
    get_static_long_field: fields::get_static_long_field,
    get_static_float_field: fields::get_static_float_field,
    get_static_double_field: fields::get_static_double_field,

    set_static_object_field: fields::set_static_object_field,
    set_static_boolean_field: fields::set_static_boolean_field,
    set_static_byte_field: fields::set_static_byte_field,
    set_static_char_field: fields::set_static_char_field,
    set_static_short_field: fields::set_static_short_field,
    set_static_int_field: fields::set_static_int_field,
    set_static_long_field: fields::set_static_long_field,
    set_static_float_field: fields::set_static_float_field,
    set_static_double_field: fields::set_static_double_field,

    new_string: strings::new_string,
    get_string_length: strings::get_string_length,
    get_string_chars: strings::get_string_chars,
    release_string_chars: strings::release_string_chars,
    new_string_utf: strings::new_string_utf,
    get_string_utf_length: strings::get_string_utf_length,
    get_string_utf_chars: strings::get_string_utf_chars,
    release_string_utf_chars: strings::release_string_utf_chars,

    get_array_length: arrays::get_array_length,
    new_object_array: arrays::new_object_array,
    get_object_array_element: arrays::get_object_array_element,
    set_object_array_element: arrays::set_object_array_element,

    new_boolean_array: arrays::new_boolean_array,
    new_byte_array: arrays::new_byte_array,
    new_char_array: arrays::new_char_array,
    new_short_array: arrays::new_short_array,
    new_int_array: arrays::new_int_array,
    new_long_array: arrays::new_long_array,
    new_float_array: arrays::new_float_array,
    new_double_array: arrays::new_double_array,

    get_boolean_array_elements: arrays::get_boolean_array_elements,
    get_byte_array_elements: arrays::get_byte_array_elements,
    get_char_array_elements: arrays::get_char_array_elements,
    get_short_array_elements: arrays::get_short_array_elements,
    get_int_array_elements: arrays::get_int_array_elements,
    get_long_array_elements: arrays::get_long_array_elements,
    get_float_array_elements: arrays::get_float_array_elements,
    get_double_array_elements: arrays::get_double_array_elements,

    release_boolean_array_elements: arrays::release_boolean_array_elements,
    release_byte_array_elements: arrays::release_byte_array_elements,
    release_char_array_elements: arrays::release_char_array_elements,
    release_short_array_elements: arrays::release_short_array_elements,
    release_int_array_elements: arrays::release_int_array_elements,
    release_long_array_elements: arrays::release_long_array_elements,
    release_float_array_elements: arrays::release_float_array_elements,
    release_double_array_elements: arrays::release_double_array_elements,

    get_boolean_array_region: arrays::get_boolean_array_region,
    get_byte_array_region: arrays::get_byte_array_region,
    get_char_array_region: arrays::get_char_array_region,
    get_short_array_region: arrays::get_short_array_region,
    get_int_array_region: arrays::get_int_array_region,
    get_long_array_region: arrays::get_long_array_region,
    get_float_array_region: arrays::get_float_array_region,
    get_double_array_region: arrays::get_double_array_region,

    set_boolean_array_region: arrays::set_boolean_array_region,
    set_byte_array_region: arrays::set_byte_array_region,
    set_char_array_region: arrays::set_char_array_region,
    set_short_array_region: arrays::set_short_array_region,
    set_int_array_region: arrays::set_int_array_region,
    set_long_array_region: arrays::set_long_array_region,
    set_float_array_region: arrays::set_float_array_region,
    set_double_array_region: arrays::set_double_array_region,

    register_natives: native_misc::register_natives,
    unregister_natives: native_misc::unregister_natives,
    monitor_enter: native_misc::monitor_enter,
    monitor_exit: native_misc::monitor_exit,
    get_java_vm: native_misc::get_java_vm,
    get_string_region: strings::get_string_region,
    get_string_utf_region: strings::get_string_utf_region,
    get_primitive_array_critical: arrays::get_primitive_array_critical,
    release_primitive_array_critical: arrays::release_primitive_array_critical,
    get_string_critical: strings::get_string_critical,
    release_string_critical: strings::release_string_critical,
    new_weak_global_ref: references::new_weak_global_ref,
    delete_weak_global_ref: references::delete_weak_global_ref,
    exception_check: exceptions::exception_check,
    new_direct_byte_buffer: native_misc::new_direct_byte_buffer,
    get_direct_buffer_address: native_misc::get_direct_buffer_address,
    get_direct_buffer_capacity: native_misc::get_direct_buffer_capacity,
    get_object_ref_type: references::get_object_ref_type,
    get_module: version_class::get_module,
    is_virtual_thread: version_class::is_virtual_thread,
    get_string_utf_length_as_long: strings::get_string_utf_length_as_long,
};

/// Dereferences a C `JNIEnv*` pointer into our [`JniEnvBox`].
///
/// # Safety
/// `env` must be either null or a live `JNIEnv*` issued by Ristretto's JNI runtime.
#[inline]
pub(crate) unsafe fn env_ref<'a>(env: *mut JNIEnv) -> Option<&'a JniEnvBox> {
    if env.is_null() {
        return None;
    }
    // SAFETY: Caller passes a valid `JNIEnv*` whose backing struct is `JniEnvBox`.
    Some(unsafe { &*env.cast::<JniEnvBox>() })
}

/// Runs an async VM future synchronously from inside a JNI C function, marking `in_upcall_depth`
/// so cross-OS-thread logical reuse on `current_thread` Tokio helpers is authorized strictly while
/// this OS thread is blocked inside the upcall.
#[inline]
pub(crate) fn run_async<F, R>(env: &JniEnvBox, future: F) -> R
where
    F: Future<Output = R> + Send,
    R: Send,
{
    struct UpcallGuard<'a>(&'a JniEnvBox);
    impl Drop for UpcallGuard<'_> {
        fn drop(&mut self) {
            self.0
                .in_upcall_depth
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    env.in_upcall_depth
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let _guard = UpcallGuard(env);
    block_on_upcall(env.runtime.tokio_handle.as_ref(), future)
}

/// Reads a NUL-terminated Modified UTF-8 C string into a Rust `String`.
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string.
pub(crate) unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `ptr` is NUL-terminated.
    let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    if let Ok(text) = ristretto_classfile::mutf8::from_bytes(bytes) {
        return Some(text);
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Runs an FFI body inside `catch_unwind` so an internal Rust panic never aborts the host
/// process across a C-ABI `extern "system"` / `extern "C"` boundary.
#[inline]
pub(crate) fn ffi_guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(default)
}

/// Converts a Ristretto [`Error`] into a pending Java `Throwable` on `env`.
pub(crate) fn set_error_as_exception(env: &JniEnvBox, error: Error) {
    match error {
        Error::Throwable(throwable) => {
            env.set_pending_exception(throwable);
        }
        other => {
            let thread = Arc::clone(&env.thread);
            match run_async(env, async move {
                convert_error_to_throwable(&thread, other).await
            }) {
                Ok(throwable) | Err(Error::Throwable(throwable)) => {
                    env.set_pending_exception(throwable);
                }
                Err(_) => {}
            }
        }
    }
}

/// Raises a specific [`JavaError`] as a pending Java exception on `env`.
pub(crate) fn throw_java_error(env: &JniEnvBox, error: JavaError) {
    set_error_as_exception(env, error.into());
}

/// Raises a named Java exception class (e.g. `"java/lang/InstantiationException"`) with `message`
/// as a pending Java exception on `env`.
pub(crate) fn throw_exception_by_name(env: &JniEnvBox, class_name: &str, message: String) {
    let thread = Arc::clone(&env.thread);
    let class_name = class_name.to_string();
    let result = run_async(env, async move {
        use ristretto_types::JavaObject;
        let msg_val = message.to_object(&*thread).await?;
        let ex_class = thread.class(&class_name).await?;
        thread
            .object(ex_class.name(), "Ljava/lang/String;", &[msg_val])
            .await
    });
    match result {
        Ok(throwable) => env.set_pending_exception(throwable),
        Err(error) => set_error_as_exception(env, error),
    }
}

/// Resolves a `jclass` mirror to its [`Class`], optionally initializing the class.
///
/// Rejects non-`java.lang.Class` instances (preventing `get_class`'s non-mirror fallback from
/// silently accepting arbitrary object instances where JNI requires a `jclass`).
pub(crate) fn resolve_jclass(
    env: &JniEnvBox,
    clazz: jclass,
    initialize: bool,
) -> Option<Arc<Class>> {
    let Some(gc_obj) = env.resolve_object(clazz) else {
        throw_java_error(
            env,
            JavaError::NullPointerException(Some("jclass is null".to_string())),
        );
        return None;
    };
    if !gc_obj
        .as_object_view()
        .is_ok_and(|view| view.class().name() == "java/lang/Class")
    {
        throw_java_error(
            env,
            JavaError::IllegalArgumentException("Expected java.lang.Class jclass".to_string()),
        );
        return None;
    }
    let value = ristretto_classloader::Value::Object(Some(gc_obj));
    let thread = Arc::clone(&env.thread);
    let result = run_async(env, async move {
        if initialize {
            get_class(&*thread, &value).await
        } else {
            get_class_no_init(&*thread, &value).await
        }
    });
    match result {
        Ok(class) => Some(class),
        Err(error) => {
            set_error_as_exception(env, error);
            None
        }
    }
}
