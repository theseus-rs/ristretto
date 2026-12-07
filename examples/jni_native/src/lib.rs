//! Companion Rust `cdylib` built with `jni-rs` and loaded via `System.load(...)` from Java code
//! running inside an embedded Ristretto JVM in the `jni_rs` example.

/// Logical crate/library stem used by `jni_rs` to locate the compiled shared library artifact.
pub const LIBRARY_NAME: &str = "jni_native";

/// Returns the platform shared library filename for [`LIBRARY_NAME`].
#[must_use]
pub fn library_filename() -> String {
    if cfg!(target_os = "macos") {
        format!("lib{LIBRARY_NAME}.dylib")
    } else if cfg!(target_os = "windows") {
        format!("{LIBRARY_NAME}.dll")
    } else {
        format!("lib{LIBRARY_NAME}.so")
    }
}

#[cfg(not(target_family = "wasm"))]
mod native_exports {
    use jni::errors::ThrowRuntimeExAndDefault;
    use jni::objects::{JClass, JIntArray, JObject, JString, JValue};
    use jni::strings::JNIString;
    use jni::sys::{JNI_VERSION_1_8, JavaVM, jint};
    use jni::{EnvUnowned, jni_sig, jni_str};
    use std::ffi::c_void;

    /// `JNI_OnLoad` entry point invoked by Ristretto when Java calls `System.load(...)`.
    #[expect(
        unsafe_code,
        reason = "JNI_OnLoad must be exported with an unmangled C symbol"
    )]
    #[unsafe(no_mangle)]
    pub extern "system" fn JNI_OnLoad(_vm: *mut JavaVM, _reserved: *mut c_void) -> jint {
        JNI_VERSION_1_8
    }

    /// `public static native String greet(String name)` on `JniDemo`.
    #[expect(
        unsafe_code,
        reason = "JNI native method must be exported with an unmangled symbol"
    )]
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_JniDemo_greet<'caller>(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        name: JString<'caller>,
    ) -> JString<'caller> {
        let outcome = unowned_env.with_env(|env| -> jni::errors::Result<JString<'caller>> {
            let input = name.try_to_string(env)?;
            JString::from_str(env, format!("Hello from Rust jni-rs cdylib, {input}!"))
        });
        outcome.resolve::<ThrowRuntimeExAndDefault>()
    }

    /// `public static native int sumArray(int[] values)` on `JniDemo`.
    #[expect(
        unsafe_code,
        reason = "JNI native method must be exported with an unmangled symbol"
    )]
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_JniDemo_sumArray<'caller>(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        values: JIntArray<'caller>,
    ) -> jint {
        let outcome = unowned_env.with_env(|env| -> jni::errors::Result<jint> {
            let len = values.len(env)?;
            let mut buf = vec![0i32; len];
            values.get_region(env, 0, &mut buf)?;
            Ok(buf.into_iter().fold(0i32, i32::wrapping_add))
        });
        outcome.resolve::<ThrowRuntimeExAndDefault>()
    }

    /// `public static native int invokeCallback(JniDemo target, int value)` on `JniDemo`.
    #[expect(
        unsafe_code,
        reason = "JNI native method must be exported with an unmangled symbol"
    )]
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_JniDemo_invokeCallback<'caller>(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        target: JObject<'caller>,
        value: jint,
    ) -> jint {
        let outcome = unowned_env.with_env(|env| -> jni::errors::Result<jint> {
            env.call_method(
                &target,
                jni_str!("transform"),
                jni_sig!("(I)I"),
                &[JValue::Int(value)],
            )?
            .i()
        });
        outcome.resolve::<ThrowRuntimeExAndDefault>()
    }

    /// `public static native int throwIfNegative(int value)` on `JniDemo`.
    #[expect(
        unsafe_code,
        reason = "JNI native method must be exported with an unmangled symbol"
    )]
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_JniDemo_throwIfNegative<'caller>(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        value: jint,
    ) -> jint {
        let outcome = unowned_env.with_env(|env| -> jni::errors::Result<jint> {
            if value < 0 {
                env.throw_new(
                    jni_str!("java/lang/IllegalArgumentException"),
                    JNIString::new(format!("negative value: {value}")),
                )?;
                return Ok(0);
            }
            Ok(value.saturating_mul(2))
        });
        outcome.resolve::<ThrowRuntimeExAndDefault>()
    }
}
