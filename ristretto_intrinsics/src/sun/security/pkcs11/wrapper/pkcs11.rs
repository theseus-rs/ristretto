pub(crate) mod cipher;
pub(crate) mod digest;
pub(crate) mod key;
pub(crate) mod lifecycle;
pub(crate) mod object;
pub(crate) mod random;
pub(crate) mod session;
pub(crate) mod sign;

pub use cipher::*;
pub use digest::*;
pub use key::*;
pub use lifecycle::*;
pub use object::*;
pub use random::*;
pub use session::*;
pub use sign::*;

#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::convert::{
    throw_pkcs11_exception, throw_pkcs11_runtime_exception,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{CKR_OK, CkRv, Pkcs11Module, pkcs11_state};
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::Value;
#[cfg(target_family = "wasm")]
use ristretto_types::JavaError::IoException;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::Result;
use ristretto_types::Thread;
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
async fn get_module<T: Thread + 'static>(
    thread: &Arc<T>,
    receiver: &Value,
) -> Result<Arc<Pkcs11Module>> {
    if receiver.is_null() {
        return Err(throw_pkcs11_runtime_exception(thread, "PKCS11 receiver is null").await);
    }
    let id = receiver.as_object_ref()?.value("pNativeData")?.as_i64()?;
    if let Some(module) = pkcs11_state(thread.as_ref())?.get(id) {
        return Ok(module);
    }
    Err(throw_pkcs11_runtime_exception(thread, "PKCS11 module is not connected").await)
}

#[cfg(not(target_family = "wasm"))]
async fn require_fn<T: Thread + 'static, F>(
    thread: &Arc<T>,
    opt: Option<F>,
    name: &str,
) -> Result<F> {
    let Some(func) = opt else {
        return Err(throw_pkcs11_runtime_exception(
            thread,
            &format!("PKCS#11 function not supported: {name}"),
        )
        .await);
    };
    Ok(func)
}

#[cfg(target_family = "wasm")]
async fn wasm_unsupported<T: Thread + 'static>(thread: &Arc<T>) -> ristretto_types::Error {
    let _ = thread;
    IoException("PKCS#11 native libraries are not supported on WebAssembly".to_string()).into()
}

#[cfg(not(target_family = "wasm"))]
async fn check_rv<T: Thread + 'static>(thread: &Arc<T>, rv: CkRv) -> Result<()> {
    if rv == CKR_OK {
        Ok(())
    } else {
        Err(throw_pkcs11_exception(thread, rv, None).await)
    }
}

#[cfg(not(target_family = "wasm"))]
fn buf_mut_ptr_or_dummy(buf: &mut [u8], dummy: &mut u8) -> *mut u8 {
    if buf.is_empty() {
        dummy
    } else {
        buf.as_mut_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Value;
    use ristretto_types::{JavaObject, Parameters, Result};

    #[tokio::test]
    async fn test_library_lifecycle_and_disconnected_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        assert_eq!(
            initialize_library(thread.clone(), Parameters::new(vec![Value::from(true)]))?,
            None
        );
        assert_eq!(
            finalize_library(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            disconnect_1(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            None
        );

        let missing = "nonexistent_pkcs11_module_ristretto_test"
            .to_object(&thread)
            .await?;
        let conn_err = connect_1(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), missing, Value::Object(None)]),
        )
        .await;
        assert!(conn_err.is_err());

        // Calling a Cryptoki function on a null/unconnected receiver throws PKCS11RuntimeException
        let info_err = c_get_info(thread.clone(), Parameters::new(vec![Value::Object(None)])).await;
        assert!(info_err.is_err());

        // Check JDK 11 lifecycle methods
        let (_vm11, thread11) = crate::test::java11_thread().await?;
        assert_eq!(
            free_mechanism(thread11.clone(), Parameters::new(vec![Value::Long(42)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            disconnect_0(thread11, Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        Ok(())
    }

    #[cfg(unix)]
    #[expect(
        unsafe_code,
        reason = "mock Cryptoki C callbacks for testing PKCS#11 intrinsics"
    )]
    mod mock_pkcs11 {
        use super::*;
        use crate::sun::security::pkcs11::ffi::{
            CK_UNAVAILABLE_INFORMATION, CKA_ALWAYS_SENSITIVE, CKA_CLASS, CKA_KEY_TYPE, CKA_LOCAL,
            CKA_NEVER_EXTRACTABLE, CKA_SENSITIVE, CKA_VALUE, CKK_DH, CKK_DSA, CKK_EC, CKK_RSA,
            CKM_TLS12_KEY_AND_MAC_DERIVE, CKO_PRIVATE_KEY, CKO_PUBLIC_KEY, CKO_SECRET_KEY,
            CKR_ARGUMENTS_BAD, CKR_ATTRIBUTE_SENSITIVE, CKR_ATTRIBUTE_TYPE_INVALID,
            CKR_BUFFER_TOO_SMALL, CKR_FUNCTION_FAILED, CkAttribute, CkByte, CkCInitializeArgs,
            CkFlags, CkFunctionList, CkFunctionList30, CkMechanism, CkNotify, CkObjectHandle,
            CkSessionHandle, CkSessionInfo, CkSlotId, CkUlong, CkUserType, CkUtf8Char, CkVersion,
        };
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::VM;
        use std::ffi::c_void;
        use std::ptr;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static SIGN_RETRY_DONE: AtomicBool = AtomicBool::new(false);
        static SIGN_FINAL_RETRY_DONE: AtomicBool = AtomicBool::new(false);
        static WRAP_RETRY_DONE: AtomicBool = AtomicBool::new(false);
        static KEYPAIR_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
        static CANCEL_CALLS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn mock_initialize(p_args: *mut c_void) -> CkRv {
            if !p_args.is_null() {
                // SAFETY: caller passes a valid `CkCInitializeArgs`.
                let args = unsafe { &*p_args.cast::<CkCInitializeArgs>() };
                if let (Some(create), Some(lock), Some(unlock), Some(destroy)) = (
                    args.create_mutex,
                    args.lock_mutex,
                    args.unlock_mutex,
                    args.destroy_mutex,
                ) {
                    // Exercise both null-pointer error branches and valid mutex lifecycle.
                    // SAFETY: invoking the Rust mutex callbacks provided by `c_initialize`.
                    unsafe {
                        let _ = create(ptr::null_mut());
                        let _ = lock(ptr::null_mut());
                        let _ = unlock(ptr::null_mut());
                        let _ = destroy(ptr::null_mut());
                        let mut m: *mut c_void = ptr::null_mut();
                        if create(&raw mut m) == CKR_OK && !m.is_null() {
                            let _ = lock(m);
                            let _ = unlock(m);
                            let _ = destroy(m);
                        }
                    }
                }
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_open_session(
            _slot: CkSlotId,
            _flags: CkFlags,
            _app: *mut c_void,
            _notify: CkNotify,
            ph_session: *mut CkSessionHandle,
        ) -> CkRv {
            if !ph_session.is_null() {
                // SAFETY: caller provides writable handle pointer.
                unsafe {
                    *ph_session = 77;
                }
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_close_session(_sess: CkSessionHandle) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_get_session_info(
            sess: CkSessionHandle,
            p_info: *mut CkSessionInfo,
        ) -> CkRv {
            if !p_info.is_null() {
                // SAFETY: caller provides writable `CkSessionInfo`.
                unsafe {
                    (*p_info).slot_id = 1;
                    (*p_info).state = 3;
                    (*p_info).flags = 4;
                    (*p_info).ul_device_error = sess;
                }
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_session_cancel(_sess: CkSessionHandle, _flags: CkFlags) -> CkRv {
            CANCEL_CALLS.fetch_add(1, Ordering::Relaxed);
            CKR_OK
        }

        unsafe extern "C" fn mock_get_op_state(
            _sess: CkSessionHandle,
            p_state: *mut CkByte,
            pul_len: *mut CkUlong,
        ) -> CkRv {
            let payload = b"opstate";
            if pul_len.is_null() {
                return CKR_ARGUMENTS_BAD;
            }
            if p_state.is_null() {
                // SAFETY: caller provides writable length pointer.
                unsafe {
                    *pul_len = payload.len() as CkUlong;
                }
                return CKR_OK;
            }
            // SAFETY: caller allocated at least `payload.len()` bytes.
            unsafe {
                ptr::copy_nonoverlapping(payload.as_ptr(), p_state, payload.len());
                *pul_len = payload.len() as CkUlong;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_set_op_state(
            _sess: CkSessionHandle,
            _p_state: *mut CkByte,
            _len: CkUlong,
            _enc: CkObjectHandle,
            _auth: CkObjectHandle,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_login(
            _sess: CkSessionHandle,
            _user: CkUserType,
            _pin: *mut CkUtf8Char,
            _pin_len: CkUlong,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_logout(_sess: CkSessionHandle) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_sign_init(
            _sess: CkSessionHandle,
            _mech: *mut CkMechanism,
            _key: CkObjectHandle,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_sign(
            sess: CkSessionHandle,
            _data: *mut CkByte,
            _data_len: CkUlong,
            p_sig: *mut CkByte,
            pul_sig_len: *mut CkUlong,
        ) -> CkRv {
            if sess == 2 && !SIGN_RETRY_DONE.swap(true, Ordering::SeqCst) {
                // SAFETY: caller passes valid length pointer.
                unsafe {
                    *pul_sig_len = 12;
                }
                return CKR_BUFFER_TOO_SMALL;
            }
            let sig = b"sig-bytes-12";
            // SAFETY: caller buffer is at least `sig.len()`.
            unsafe {
                ptr::copy_nonoverlapping(sig.as_ptr(), p_sig, sig.len());
                *pul_sig_len = sig.len() as CkUlong;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_sign_update(
            _sess: CkSessionHandle,
            _part: *mut CkByte,
            _len: CkUlong,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_sign_final(
            sess: CkSessionHandle,
            p_sig: *mut CkByte,
            pul_sig_len: *mut CkUlong,
        ) -> CkRv {
            if sess == 2 && !SIGN_FINAL_RETRY_DONE.swap(true, Ordering::SeqCst) {
                // SAFETY: caller passes valid length pointer.
                unsafe {
                    *pul_sig_len = 8;
                }
                return CKR_BUFFER_TOO_SMALL;
            }
            let sig = b"final-08";
            // SAFETY: caller buffer is at least `sig.len()`.
            unsafe {
                ptr::copy_nonoverlapping(sig.as_ptr(), p_sig, sig.len());
                *pul_sig_len = sig.len() as CkUlong;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_sign_recover(
            _sess: CkSessionHandle,
            _data: *mut CkByte,
            _data_len: CkUlong,
            p_sig: *mut CkByte,
            pul_sig_len: *mut CkUlong,
        ) -> CkRv {
            let out = b"recov";
            // SAFETY: caller allocated output buffer of sufficient size.
            unsafe {
                ptr::copy_nonoverlapping(out.as_ptr(), p_sig, out.len());
                *pul_sig_len = out.len() as CkUlong;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_verify(
            _sess: CkSessionHandle,
            _data: *mut CkByte,
            _data_len: CkUlong,
            _sig: *mut CkByte,
            _sig_len: CkUlong,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_verify_final(
            _sess: CkSessionHandle,
            _sig: *mut CkByte,
            _sig_len: CkUlong,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_generate_key(
            _sess: CkSessionHandle,
            _mech: *mut CkMechanism,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
            ph_key: *mut CkObjectHandle,
        ) -> CkRv {
            // SAFETY: caller passes valid handle pointer.
            unsafe {
                *ph_key = 101;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_generate_key_pair(
            _sess: CkSessionHandle,
            _mech: *mut CkMechanism,
            _pub_tmpl: *mut CkAttribute,
            _pub_count: CkUlong,
            _priv_tmpl: *mut CkAttribute,
            _priv_count: CkUlong,
            ph_pub: *mut CkObjectHandle,
            ph_priv: *mut CkObjectHandle,
        ) -> CkRv {
            if KEYPAIR_ATTEMPTS.fetch_add(1, Ordering::SeqCst) == 0 {
                return CKR_FUNCTION_FAILED;
            }
            // SAFETY: caller passes valid output pointers.
            unsafe {
                *ph_pub = 201;
                *ph_priv = 202;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_wrap_key(
            sess: CkSessionHandle,
            _mech: *mut CkMechanism,
            _wrap_key: CkObjectHandle,
            _key: CkObjectHandle,
            p_wrapped: *mut CkByte,
            pul_len: *mut CkUlong,
        ) -> CkRv {
            if sess == 3 {
                return CKR_FUNCTION_FAILED;
            }
            if sess == 2 && !WRAP_RETRY_DONE.swap(true, Ordering::SeqCst) {
                // SAFETY: caller passes valid length pointer.
                unsafe {
                    *pul_len = 10;
                }
                return CKR_BUFFER_TOO_SMALL;
            }
            let wrapped = b"wrappedkey";
            // SAFETY: caller buffer is at least `wrapped.len()`.
            unsafe {
                ptr::copy_nonoverlapping(wrapped.as_ptr(), p_wrapped, wrapped.len());
                *pul_len = wrapped.len() as CkUlong;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_unwrap_key(
            _sess: CkSessionHandle,
            _mech: *mut CkMechanism,
            _unwrap_key: CkObjectHandle,
            _wrapped: *mut CkByte,
            _wrapped_len: CkUlong,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
            ph_key: *mut CkObjectHandle,
        ) -> CkRv {
            // SAFETY: caller passes valid handle pointer.
            unsafe {
                *ph_key = 301;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_derive_key(
            _sess: CkSessionHandle,
            _mech: *mut CkMechanism,
            _base: CkObjectHandle,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
            ph_key: *mut CkObjectHandle,
        ) -> CkRv {
            if !ph_key.is_null() {
                // SAFETY: non-null handle pointer.
                unsafe {
                    *ph_key = 401;
                }
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_create_object(
            _sess: CkSessionHandle,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
            ph_obj: *mut CkObjectHandle,
        ) -> CkRv {
            // SAFETY: caller passes valid handle pointer.
            unsafe {
                *ph_obj = 501;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_copy_object(
            _sess: CkSessionHandle,
            _obj: CkObjectHandle,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
            ph_new: *mut CkObjectHandle,
        ) -> CkRv {
            // SAFETY: caller passes valid handle pointer.
            unsafe {
                *ph_new = 502;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_destroy_object(
            _sess: CkSessionHandle,
            _obj: CkObjectHandle,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_set_attr(
            _sess: CkSessionHandle,
            _obj: CkObjectHandle,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_find_init(
            _sess: CkSessionHandle,
            _tmpl: *mut CkAttribute,
            _count: CkUlong,
        ) -> CkRv {
            CKR_OK
        }

        unsafe extern "C" fn mock_find_objects(
            _sess: CkSessionHandle,
            ph_objs: *mut CkObjectHandle,
            max_count: CkUlong,
            pul_found: *mut CkUlong,
        ) -> CkRv {
            let n = max_count.min(2);
            for i in 0..usize::try_from(n).unwrap_or(0) {
                // SAFETY: `i < max_count`.
                unsafe {
                    *ph_objs.add(i) = 600 + (i as CkObjectHandle);
                }
            }
            // SAFETY: valid out pointer.
            unsafe {
                *pul_found = n;
            }
            CKR_OK
        }

        unsafe extern "C" fn mock_find_final(_sess: CkSessionHandle) -> CkRv {
            CKR_OK
        }

        unsafe fn write_attr_bytes(attr: &mut CkAttribute, bytes: &[u8]) {
            if !attr.p_value.is_null() {
                // SAFETY: caller allocated `ul_value_len` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        attr.p_value.cast::<u8>(),
                        bytes.len(),
                    );
                }
            }
            attr.ul_value_len = bytes.len() as CkUlong;
        }

        unsafe extern "C" fn mock_get_attr(
            _sess: CkSessionHandle,
            obj: CkObjectHandle,
            tmpl: *mut CkAttribute,
            count: CkUlong,
        ) -> CkRv {
            let n = usize::try_from(count).unwrap_or(0);
            // SAFETY: `tmpl` points to `n` valid `CkAttribute` entries.
            let attrs = unsafe { std::slice::from_raw_parts_mut(tmpl, n) };
            if obj == 20 {
                // Pass 1 returns CKR_ATTRIBUTE_SENSITIVE with CK_UNAVAILABLE_INFORMATION
                if let Some(first) = attrs.first_mut() {
                    first.ul_value_len = CK_UNAVAILABLE_INFORMATION;
                }
                return CKR_ATTRIBUTE_SENSITIVE;
            }
            if obj == 21 {
                // Pass 1 succeeds, pass 2 returns CKR_ATTRIBUTE_TYPE_INVALID
                let is_pass2 = attrs.iter().any(|a| !a.p_value.is_null());
                if is_pass2 {
                    if let Some(first) = attrs.first_mut() {
                        first.ul_value_len = CK_UNAVAILABLE_INFORMATION;
                    }
                    return CKR_ATTRIBUTE_TYPE_INVALID;
                }
                for a in attrs {
                    a.ul_value_len = 4;
                }
                return CKR_OK;
            }
            if obj == 22 {
                // Normal attr + unavailable attr on pass 2
                let is_pass2 = attrs.iter().any(|a| !a.p_value.is_null());
                for (idx, a) in attrs.iter_mut().enumerate() {
                    if idx == 1 && is_pass2 {
                        a.ul_value_len = CK_UNAVAILABLE_INFORMATION;
                    } else {
                        // SAFETY: writes 4 bytes or sets length = 4.
                        unsafe {
                            write_attr_bytes(a, &[1, 2, 3, 4]);
                        }
                    }
                }
                return CKR_OK;
            }

            // Key profiles for `getNativeKeyInfo`:
            // 10=SECRET(non-sens), 11=RSA PRIV, 12=DSA PRIV, 13=DH PRIV,
            // 14=EC PUB, 15=EC PRIV, 16=UNKNOWN PRIV, 17=SECRET(sensitive), 18=OTHER CLASS
            let (key_class, key_type, sensitive): (CkUlong, CkUlong, u8) = match obj {
                11 => (CKO_PRIVATE_KEY, CKK_RSA, 0),
                12 => (CKO_PRIVATE_KEY, CKK_DSA, 0),
                13 => (CKO_PRIVATE_KEY, CKK_DH, 0),
                14 => (CKO_PUBLIC_KEY, CKK_EC, 0),
                15 => (CKO_PRIVATE_KEY, CKK_EC, 0),
                16 => (CKO_PRIVATE_KEY, 99, 0),
                17 => (CKO_SECRET_KEY, 0, 1),
                18 => (99, 0, 0),
                _ => (CKO_SECRET_KEY, 0, 0),
            };
            for a in attrs {
                let bytes: Vec<u8> = match a.type_ {
                    CKA_CLASS => key_class.to_ne_bytes().to_vec(),
                    CKA_KEY_TYPE => key_type.to_ne_bytes().to_vec(),
                    CKA_SENSITIVE => vec![sensitive],
                    CKA_ALWAYS_SENSITIVE | CKA_NEVER_EXTRACTABLE | CKA_LOCAL => vec![1],
                    CKA_VALUE => vec![0xAA, 0xBB, 0xCC, 0xDD],
                    _ => {
                        a.ul_value_len = CK_UNAVAILABLE_INFORMATION;
                        continue;
                    }
                };
                // SAFETY: writes `bytes` into attribute buffer or sets required length.
                unsafe {
                    write_attr_bytes(a, &bytes);
                }
            }
            CKR_OK
        }

        async fn make_mech<T: Thread + 'static>(thread: &Arc<T>, mech_id: i64) -> Result<Value> {
            let cls = thread
                .class("sun/security/pkcs11/wrapper/CK_MECHANISM")
                .await?;
            let mut obj = Object::new(cls)?;
            obj.set_value("mechanism", Value::Long(mech_id))?;
            obj.set_value("pParameter", Value::Object(None))?;
            Ok(Value::new_object(
                thread.vm()?.garbage_collector(),
                Reference::Object(obj),
            ))
        }

        async fn make_attr<T: Thread + 'static>(
            thread: &Arc<T>,
            attr_type: i64,
            val: Value,
        ) -> Result<Value> {
            let cls = thread
                .class("sun/security/pkcs11/wrapper/CK_ATTRIBUTE")
                .await?;
            let mut obj = Object::new(cls)?;
            obj.set_value("type", Value::Long(attr_type))?;
            obj.set_value("pValue", val)?;
            Ok(Value::new_object(
                thread.vm()?.garbage_collector(),
                Reference::Object(obj),
            ))
        }

        async fn make_attr_array<T: Thread + 'static>(
            thread: &Arc<T>,
            elems: Vec<Value>,
        ) -> Result<Value> {
            let arr_cls = thread
                .class("[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;")
                .await?;
            Ok(Value::new_object(
                thread.vm()?.garbage_collector(),
                Reference::try_from((arr_cls, elems))?,
            ))
        }

        fn build_mock_fn_list() -> CkFunctionList {
            // SAFETY: all-zero `CkFunctionList` has `None` for all function pointers.
            let mut fl: CkFunctionList = unsafe { std::mem::zeroed() };
            fl.version = CkVersion { major: 3, minor: 0 };
            fl.c_initialize = Some(mock_initialize);
            fl.c_open_session = Some(mock_open_session);
            fl.c_close_session = Some(mock_close_session);
            fl.c_get_session_info = Some(mock_get_session_info);
            fl.c_get_operation_state = Some(mock_get_op_state);
            fl.c_set_operation_state = Some(mock_set_op_state);
            fl.c_login = Some(mock_login);
            fl.c_logout = Some(mock_logout);
            fl.c_sign_init = Some(mock_sign_init);
            fl.c_sign = Some(mock_sign);
            fl.c_sign_update = Some(mock_sign_update);
            fl.c_sign_final = Some(mock_sign_final);
            fl.c_sign_recover_init = Some(mock_sign_init);
            fl.c_sign_recover = Some(mock_sign_recover);
            fl.c_verify_init = Some(mock_sign_init);
            fl.c_verify = Some(mock_verify);
            fl.c_verify_update = Some(mock_sign_update);
            fl.c_verify_final = Some(mock_verify_final);
            fl.c_verify_recover_init = Some(mock_sign_init);
            fl.c_verify_recover = Some(mock_sign_recover);
            fl.c_generate_key = Some(mock_generate_key);
            fl.c_generate_key_pair = Some(mock_generate_key_pair);
            fl.c_wrap_key = Some(mock_wrap_key);
            fl.c_unwrap_key = Some(mock_unwrap_key);
            fl.c_derive_key = Some(mock_derive_key);
            fl.c_create_object = Some(mock_create_object);
            fl.c_copy_object = Some(mock_copy_object);
            fl.c_destroy_object = Some(mock_destroy_object);
            fl.c_get_attribute_value = Some(mock_get_attr);
            fl.c_set_attribute_value = Some(mock_set_attr);
            fl.c_find_objects_init = Some(mock_find_init);
            fl.c_find_objects = Some(mock_find_objects);
            fl.c_find_objects_final = Some(mock_find_final);
            fl
        }

        #[tokio::test]
        #[expect(clippy::too_many_lines)]
        async fn test_mock_pkcs11_sign_key_object_and_session() -> Result<()> {
            let (vm, thread) = crate::test::thread().await?;
            let gc = vm.garbage_collector();

            let fl = build_mock_fn_list();
            // SAFETY: all-zero `CkFunctionList30` is valid.
            let mut fl30: CkFunctionList30 = unsafe { std::mem::zeroed() };
            fl30.base = fl;
            fl30.c_session_cancel = Some(mock_session_cancel);
            let module = Pkcs11Module::from_test_fns(&fl, Some(&fl30), fl.version);
            let mod_id = pkcs11_state(thread.as_ref())?.insert(module);

            let p11_cls = thread.class("sun/security/pkcs11/wrapper/PKCS11").await?;
            let mut p11_obj = Object::new(p11_cls)?;
            p11_obj.set_value("pNativeData", Value::Long(mod_id))?;
            let receiver = Value::new_object(gc, Reference::Object(p11_obj));

            // 1. Lifecycle + mutex callbacks + session ops + v3.0 C_SessionCancel
            let init_args_cls = thread
                .class("sun/security/pkcs11/wrapper/CK_C_INITIALIZE_ARGS")
                .await?;
            let mut init_args = Object::new(init_args_cls)?;
            init_args.set_value("flags", Value::Long(2))?;
            init_args.set_value("CreateMutex", receiver.clone())?;
            let init_val = Value::new_object(gc, Reference::Object(init_args));
            c_initialize(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), init_val]),
            )
            .await?;

            let sess = c_open_session(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(4),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )
            .await?
            .expect("session")
            .as_i64()?;
            assert_eq!(sess, 77);
            assert!(
                c_get_session_info(
                    thread.clone(),
                    Parameters::new(vec![receiver.clone(), Value::Long(sess)]),
                )
                .await?
                .is_some()
            );
            c_session_cancel(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(sess), Value::Long(1)]),
            )
            .await?;
            assert!(CANCEL_CALLS.load(Ordering::Relaxed) >= 1);

            let op_state = c_get_operation_state(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(sess)]),
            )
            .await?
            .expect("op_state");
            c_set_operation_state(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(sess),
                    op_state,
                    Value::Long(0),
                    Value::Long(0),
                ]),
            )
            .await?;
            assert!(
                c_set_operation_state(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(sess),
                        Value::Object(None),
                        Value::Long(0),
                        Value::Long(0),
                    ]),
                )
                .await
                .is_err()
            );
            let pin = Value::new_object(
                gc,
                Reference::CharArray(vec![u16::from(b'1'), u16::from(b'2')]),
            );
            c_login(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(sess),
                    Value::Long(1),
                    pin,
                ]),
            )
            .await?;
            c_login(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(sess),
                    Value::Long(1),
                    Value::Object(None),
                ]),
            )
            .await?;
            c_logout(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(sess)]),
            )
            .await?;
            c_close_session(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(sess)]),
            )
            .await?;

            // 2. Sign & Verify (normal + retry + recover + null checks)
            let mech = make_mech(&thread, 1).await?;
            let data = Value::new_object(gc, Reference::from(vec![1i8, 2, 3, 4]));
            let out_buf = Value::new_object(gc, Reference::from(vec![0i8; 32]));
            c_sign_init(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    mech.clone(),
                    Value::Long(10),
                ]),
            )
            .await?;
            let sig = c_sign(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), data.clone()]),
            )
            .await?
            .expect("sig");
            assert_eq!(sig.as_byte_vec_ref()?.len(), 12);
            // Retry on CKR_BUFFER_TOO_SMALL (session 2)
            SIGN_RETRY_DONE.store(false, Ordering::SeqCst);
            let sig_retry = c_sign(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(2), data.clone()]),
            )
            .await?
            .expect("sig retry");
            assert_eq!(sig_retry.as_byte_vec_ref()?.len(), 12);
            assert!(
                c_sign(
                    thread.clone(),
                    Parameters::new(vec![receiver.clone(), Value::Long(1), Value::Object(None)]),
                )
                .await
                .is_err()
            );
            c_sign_update(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(0),
                    data.clone(),
                    Value::Int(0),
                    Value::Int(4),
                ]),
            )
            .await?;
            SIGN_FINAL_RETRY_DONE.store(false, Ordering::SeqCst);
            let _ = c_sign_final(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(2), Value::Int(16)]),
            )
            .await?;
            let _ = c_sign_final(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), Value::Int(0)]),
            )
            .await?;
            c_sign_recover_init(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    mech.clone(),
                    Value::Long(10),
                ]),
            )
            .await?;
            let rec_len = c_sign_recover(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    data.clone(),
                    Value::Int(0),
                    Value::Int(4),
                    out_buf.clone(),
                    Value::Int(0),
                    Value::Int(32),
                ]),
            )
            .await?
            .expect("rec_len")
            .as_i32()?;
            assert_eq!(rec_len, 5);

            c_verify_init(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    mech.clone(),
                    Value::Long(10),
                ]),
            )
            .await?;
            c_verify(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    data.clone(),
                    sig.clone(),
                ]),
            )
            .await?;
            assert!(
                c_verify(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Object(None),
                        sig.clone(),
                    ]),
                )
                .await
                .is_err()
            );
            c_verify_update(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(0),
                    data.clone(),
                    Value::Int(0),
                    Value::Int(4),
                ]),
            )
            .await?;
            c_verify_final(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), sig.clone()]),
            )
            .await?;
            assert!(
                c_verify_final(
                    thread.clone(),
                    Parameters::new(vec![receiver.clone(), Value::Long(1), Value::Object(None)]),
                )
                .await
                .is_err()
            );
            c_verify_recover_init(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    mech.clone(),
                    Value::Long(10),
                ]),
            )
            .await?;
            let vrec_len = c_verify_recover(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    sig,
                    Value::Int(0),
                    Value::Int(12),
                    out_buf,
                    Value::Int(0),
                    Value::Int(32),
                ]),
            )
            .await?
            .expect("vrec")
            .as_i32()?;
            assert_eq!(vrec_len, 5);

            // 3. Key generation, wrap/unwrap, derive, getNativeKeyInfo & createNativeKey
            let empty_attrs = make_attr_array(&thread, Vec::new()).await?;
            assert_eq!(
                c_generate_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        mech.clone(),
                        empty_attrs.clone(),
                    ]),
                )
                .await?,
                Some(Value::Long(101))
            );
            KEYPAIR_ATTEMPTS.store(0, Ordering::SeqCst);
            let pair = c_generate_key_pair(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    mech.clone(),
                    empty_attrs.clone(),
                    empty_attrs.clone(),
                ]),
            )
            .await?
            .expect("pair");
            assert_eq!(&*pair.as_long_vec_ref()?, &[201, 202]);

            WRAP_RETRY_DONE.store(false, Ordering::SeqCst);
            let wrapped = c_wrap_key(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(2),
                    mech.clone(),
                    Value::Long(9),
                    Value::Long(10),
                ]),
            )
            .await?
            .expect("wrapped");
            assert_eq!(wrapped.as_byte_vec_ref()?.len(), 10);
            assert_eq!(
                c_unwrap_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        mech.clone(),
                        Value::Long(9),
                        wrapped,
                        empty_attrs.clone(),
                    ]),
                )
                .await?,
                Some(Value::Long(301))
            );
            assert!(
                c_unwrap_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        mech.clone(),
                        Value::Long(9),
                        Value::Object(None),
                        empty_attrs.clone(),
                    ]),
                )
                .await
                .is_err()
            );

            assert_eq!(
                c_derive_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        mech.clone(),
                        Value::Long(10),
                        empty_attrs.clone(),
                    ]),
                )
                .await?,
                Some(Value::Long(401))
            );
            let tls_mech = make_mech(&thread, i64::try_from(CKM_TLS12_KEY_AND_MAC_DERIVE)?).await?;
            assert_eq!(
                c_derive_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        tls_mech,
                        Value::Long(10),
                        empty_attrs.clone(),
                    ]),
                )
                .await?,
                Some(Value::Long(0))
            );

            // getNativeKeyInfo across all key class / type branches
            let mut plain_key_info = Value::Object(None);
            for h_key in [10i64, 11, 12, 13, 14, 15, 16, 18] {
                let info = get_native_key_info(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Long(h_key),
                        Value::Long(0),
                        Value::Object(None),
                    ]),
                )
                .await?
                .expect("key info");
                assert!(!info.is_null());
                if h_key == 10 {
                    plain_key_info = info;
                }
            }
            // Sensitive key without wrapping key -> null
            assert_eq!(
                get_native_key_info(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Long(17),
                        Value::Long(0),
                        Value::Object(None),
                    ]),
                )
                .await?,
                Some(Value::Object(None))
            );
            // Sensitive key with failing C_WrapKey (session 3) -> null
            assert_eq!(
                get_native_key_info(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(3),
                        Value::Long(17),
                        Value::Long(9),
                        mech.clone(),
                    ]),
                )
                .await?,
                Some(Value::Object(None))
            );
            // Sensitive key with retry C_WrapKey (session 2) -> serialized wrapped info
            WRAP_RETRY_DONE.store(false, Ordering::SeqCst);
            let wrapped_key_info = get_native_key_info(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(2),
                    Value::Long(17),
                    Value::Long(9),
                    mech.clone(),
                ]),
            )
            .await?
            .expect("wrapped key info");
            assert!(!wrapped_key_info.is_null());

            // createNativeKey: unwrapped, wrapped, invalid bytes, and null
            assert_eq!(
                create_native_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        plain_key_info,
                        Value::Long(0),
                        Value::Object(None),
                    ]),
                )
                .await?,
                Some(Value::Long(501))
            );
            assert_eq!(
                create_native_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        wrapped_key_info,
                        Value::Long(9),
                        mech.clone(),
                    ]),
                )
                .await?,
                Some(Value::Long(301))
            );
            let bad_info = Value::new_object(gc, Reference::from(vec![1i8, 2, 3]));
            assert!(
                create_native_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        bad_info,
                        Value::Long(0),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                create_native_key(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Object(None),
                        Value::Long(0),
                        Value::Object(None),
                    ]),
                )
                .await
                .is_err()
            );

            // 4. Object operations & C_GetAttributeValue edge cases
            assert_eq!(
                c_create_object(
                    thread.clone(),
                    Parameters::new(vec![receiver.clone(), Value::Long(1), empty_attrs.clone()]),
                )
                .await?,
                Some(Value::Long(501))
            );
            assert_eq!(
                c_copy_object(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Long(501),
                        empty_attrs.clone(),
                    ]),
                )
                .await?,
                Some(Value::Long(502))
            );
            c_set_attribute_value(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(501),
                    empty_attrs.clone(),
                ]),
            )
            .await?;
            c_destroy_object(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), Value::Long(501)]),
            )
            .await?;
            c_find_objects_init(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), empty_attrs.clone()]),
            )
            .await?;
            let found0 = c_find_objects(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), Value::Long(0)]),
            )
            .await?
            .expect("found0");
            assert!(found0.as_long_vec_ref()?.is_empty());
            let found = c_find_objects(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1), Value::Long(4)]),
            )
            .await?
            .expect("found");
            assert_eq!(&*found.as_long_vec_ref()?, &[600, 601]);
            c_find_objects_final(
                thread.clone(),
                Parameters::new(vec![receiver.clone(), Value::Long(1)]),
            )
            .await?;

            // C_GetAttributeValue: null, empty, mixed + unavailable pass 2, pass 1 sensitive, pass 2 invalid
            c_get_attribute_value(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(22),
                    Value::Object(None),
                ]),
            )
            .await?;
            c_get_attribute_value(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(22),
                    empty_attrs,
                ]),
            )
            .await?;
            let a0 = make_attr(&thread, i64::try_from(CKA_VALUE)?, Value::Object(None)).await?;
            let a1 = make_attr(&thread, i64::try_from(CKA_SENSITIVE)?, Value::Object(None)).await?;
            let attr_arr = make_attr_array(&thread, vec![a0, a1, Value::Object(None)]).await?;
            c_get_attribute_value(
                thread.clone(),
                Parameters::new(vec![
                    receiver.clone(),
                    Value::Long(1),
                    Value::Long(22),
                    attr_arr.clone(),
                ]),
            )
            .await?;
            assert!(
                c_get_attribute_value(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Long(20),
                        attr_arr.clone(),
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                c_get_attribute_value(
                    thread.clone(),
                    Parameters::new(vec![
                        receiver.clone(),
                        Value::Long(1),
                        Value::Long(21),
                        attr_arr,
                    ]),
                )
                .await
                .is_err()
            );

            // Missing function pointer -> require_fn error + v2.40 C_SessionCancel no-op
            // SAFETY: all-zero `CkFunctionList` has `None` for all entries.
            let empty_fl: CkFunctionList = unsafe { std::mem::zeroed() };
            let empty_id = pkcs11_state(thread.as_ref())?.insert(Pkcs11Module::from_test_fns(
                &empty_fl,
                None,
                CkVersion {
                    major: 2,
                    minor: 40,
                },
            ));
            let mut p11_empty =
                Object::new(thread.class("sun/security/pkcs11/wrapper/PKCS11").await?)?;
            p11_empty.set_value("pNativeData", Value::Long(empty_id))?;
            let empty_recv = Value::new_object(gc, Reference::Object(p11_empty));
            assert!(
                c_sign_init(
                    thread.clone(),
                    Parameters::new(vec![
                        empty_recv.clone(),
                        Value::Long(1),
                        mech,
                        Value::Long(1),
                    ]),
                )
                .await
                .is_err()
            );
            c_session_cancel(
                thread.clone(),
                Parameters::new(vec![empty_recv, Value::Long(1), Value::Long(0)]),
            )
            .await?;

            pkcs11_state(thread.as_ref())?.remove(mod_id);
            pkcs11_state(thread.as_ref())?.remove(empty_id);
            Ok(())
        }
    }
}
