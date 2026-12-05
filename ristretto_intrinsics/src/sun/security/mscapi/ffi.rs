//! Shared Win32 `CryptoAPI`, `CertStore`, and CNG helpers for `SunMSCAPI`.

#![expect(
    unsafe_code,
    reason = "Windows SunMSCAPI intrinsics require direct CryptoAPI, CertStore, and CNG FFI calls"
)]

use ristretto_classloader::{Reference, Value};
use ristretto_types::{Error, JavaObject, Result, Thread, VM};
use std::sync::Arc;
use windows_sys::Win32::Foundation::GetLastError;

pub(crate) async fn throw_exception<T: Thread + 'static>(
    thread: &Arc<T>,
    class_name: &str,
    message: &str,
) -> Error {
    match message.to_object(thread).await {
        Ok(msg) => match thread
            .object(class_name, "Ljava/lang/String;", &[msg])
            .await
        {
            Ok(ex) => Error::Throwable(ex),
            Err(err) => err,
        },
        Err(err) => err,
    }
}

pub(crate) fn last_error_message(prefix: &str) -> String {
    // SAFETY: `GetLastError` reads the thread-local Win32 error code.
    let code = unsafe { GetLastError() };
    format!("{prefix} (Win32 error 0x{code:08x})")
}

pub(crate) fn hresult_message(prefix: &str, hr: i32) -> String {
    format!("{prefix} (HRESULT 0x{:08x})", hr.cast_unsigned())
}

pub(crate) fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn signed_to_bytes(bytes: &[i8]) -> Vec<u8> {
    bytes.iter().map(|&byte| byte.cast_unsigned()).collect()
}

pub(crate) fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&byte| byte.cast_signed()).collect()
}

pub(crate) async fn new_byte_array<T: Thread + 'static>(
    thread: &Arc<T>,
    bytes: &[u8],
) -> Result<Value> {
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::from(bytes_to_signed(bytes)),
    )
    .await?)
}

pub(crate) fn handle_from_jlong(handle: i64) -> usize {
    #[expect(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    {
        handle as usize
    }
}

pub(crate) fn jlong_from_handle(handle: usize) -> i64 {
    #[expect(clippy::cast_possible_wrap)]
    {
        handle as i64
    }
}
