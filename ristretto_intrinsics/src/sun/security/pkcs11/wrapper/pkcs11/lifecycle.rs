#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "PKCS#11 wrapper intrinsics invoke native Cryptoki C function pointers"
    )
)]

#[cfg(target_family = "wasm")]
use super::wasm_unsupported;
#[cfg(not(target_family = "wasm"))]
use super::{check_rv, get_module, require_fn};
use crate::sun::security::pkcs11::convert::new_ck_version;
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::convert::{
    ck_ulong_to_jlong, ck_ulong_to_usize, jlong_to_ck_ulong, new_ck_info, new_ck_mechanism_info,
    new_ck_slot_info, new_ck_token_info, new_long_array,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{
    CKR_ARGUMENTS_BAD, CKR_OK, CkBbool, CkCInitializeArgs, CkInfo, CkMechanismInfo, CkRv, CkSlotId,
    CkSlotInfo, CkTokenInfo, CkUlong, Pkcs11Module,
};
use crate::sun::security::pkcs11::ffi::{CkVersion, pkcs11_state};
use ristretto_classfile::VersionSpecification::{Between, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaError::IoException;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread};
#[cfg(not(target_family = "wasm"))]
use std::ffi::{CString, c_void};
#[cfg(not(target_family = "wasm"))]
use std::ptr;
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
struct CkRustMutex {
    locked: std::sync::Mutex<bool>,
    condvar: std::sync::Condvar,
}

#[cfg(not(target_family = "wasm"))]
unsafe extern "C" fn rust_create_mutex(pp_mutex: *mut *mut c_void) -> CkRv {
    if pp_mutex.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    let mutex = Box::new(CkRustMutex {
        locked: std::sync::Mutex::new(false),
        condvar: std::sync::Condvar::new(),
    });
    // SAFETY: Caller supplies valid `pp_mutex` out-pointer.
    unsafe {
        *pp_mutex = Box::into_raw(mutex).cast::<c_void>();
    }
    CKR_OK
}

#[cfg(not(target_family = "wasm"))]
unsafe extern "C" fn rust_destroy_mutex(p_mutex: *mut c_void) -> CkRv {
    if p_mutex.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    // SAFETY: `p_mutex` was created by `rust_create_mutex`.
    unsafe {
        drop(Box::from_raw(p_mutex.cast::<CkRustMutex>()));
    }
    CKR_OK
}

#[cfg(not(target_family = "wasm"))]
unsafe extern "C" fn rust_lock_mutex(p_mutex: *mut c_void) -> CkRv {
    if p_mutex.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    // SAFETY: `p_mutex` was created by `rust_create_mutex` and remains alive until destroy.
    let mutex = unsafe { &*p_mutex.cast::<CkRustMutex>() };
    let mut guard = mutex
        .locked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while *guard {
        guard = mutex
            .condvar
            .wait(guard)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    *guard = true;
    CKR_OK
}

#[cfg(not(target_family = "wasm"))]
unsafe extern "C" fn rust_unlock_mutex(p_mutex: *mut c_void) -> CkRv {
    if p_mutex.is_null() {
        return CKR_ARGUMENTS_BAD;
    }
    // SAFETY: `p_mutex` was locked by `rust_lock_mutex`.
    let mutex = unsafe { &*p_mutex.cast::<CkRustMutex>() };
    let mut guard = mutex
        .locked
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = false;
    mutex.condvar.notify_one();
    CKR_OK
}

// ---- Lifecycle & Connection ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.initializeLibrary(Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn initialize_library<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let enable_debug = parameters.pop_bool()?;
    pkcs11_state(thread.as_ref())?.set_debug(enable_debug);
    Ok(None)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.finalizeLibrary()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn finalize_library<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.freeMechanism(J)J",
    Between(JAVA_11, JAVA_21)
)]
pub fn free_mechanism<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_handle = parameters.pop_long()?;
    Ok(Some(Value::Long(0)))
}

#[cfg_attr(not(target_family = "wasm"), expect(clippy::unused_async))]
async fn connect_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    receiver: &Value,
    module_path: &Value,
    fn_list_name: &Value,
) -> Result<CkVersion> {
    if module_path.is_null() {
        return Err(NullPointerException(Some("pkcs11ModulePath is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let path_str = module_path.as_string()?;
        let custom_sym = if fn_list_name.is_null() {
            None
        } else {
            Some(fn_list_name.as_string()?)
        };
        let module = Pkcs11Module::load(&path_str, custom_sym.as_deref()).map_err(IoException)?;
        let version = module.version;
        let id = pkcs11_state(thread.as_ref())?.insert(module);
        if !receiver.is_null() {
            receiver
                .as_object_mut()?
                .set_value("pNativeData", Value::Long(id))?;
        }
        Ok(version)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (receiver, fn_list_name);
        Err(wasm_unsupported(thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.connect(Ljava/lang/String;Ljava/lang/String;)V",
    Between(JAVA_11, JAVA_17)
)]
pub async fn connect_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fn_list_name = Value::Object(parameters.pop_reference()?);
    let module_path = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    let _ = connect_impl(&thread, &receiver, &module_path, &fn_list_name).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.connect(Ljava/lang/String;Ljava/lang/String;)Lsun/security/pkcs11/wrapper/CK_VERSION;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn connect_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fn_list_name = Value::Object(parameters.pop_reference()?);
    let module_path = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    let version = connect_impl(&thread, &receiver, &module_path, &fn_list_name).await?;
    Ok(Some(new_ck_version(&thread, version).await?))
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.disconnect()V",
    Between(JAVA_11, JAVA_17)
)]
pub fn disconnect_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop()?;
    if !receiver.is_null() {
        let id = receiver.as_object_ref()?.value("pNativeData")?.as_i64()?;
        receiver
            .as_object_mut()?
            .set_value("pNativeData", Value::Long(0))?;
        #[cfg(not(target_family = "wasm"))]
        pkcs11_state(thread.as_ref())?.remove(id);
        #[cfg(target_family = "wasm")]
        let _ = (thread, id);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.disconnect(J)V",
    GreaterThan(JAVA_17)
)]
pub fn disconnect_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_native_data = parameters.pop_long()?;
    #[cfg(not(target_family = "wasm"))]
    pkcs11_state(thread.as_ref())?.remove(p_native_data);
    #[cfg(target_family = "wasm")]
    let _ = (thread, p_native_data);
    Ok(None)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Initialize(Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_initialize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_init_args = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_initialize, "C_Initialize").await?;
        let rv = if p_init_args.is_null() {
            // SAFETY: Calls `C_Initialize(NULL)`.
            unsafe { func(ptr::null_mut()) }
        } else {
            let (flags, has_mutex_cbs, reserved_cstr) = {
                let obj = p_init_args.as_object_ref()?;
                let f = obj.value("flags")?.as_i64()?;
                let any_cb = !obj.value("CreateMutex")?.is_null()
                    || !obj.value("DestroyMutex")?.is_null()
                    || !obj.value("LockMutex")?.is_null()
                    || !obj.value("UnlockMutex")?.is_null();
                let reserved = obj
                    .value("pReserved")
                    .ok()
                    .and_then(|v| v.as_string().ok())
                    .and_then(|s| CString::new(s).ok());
                (f, any_cb, reserved)
            };
            let p_reserved = reserved_cstr
                .as_ref()
                .map_or(ptr::null_mut(), |c| c.as_ptr().cast_mut().cast::<c_void>());
            let mut args = CkCInitializeArgs {
                create_mutex: has_mutex_cbs.then_some(rust_create_mutex),
                destroy_mutex: has_mutex_cbs.then_some(rust_destroy_mutex),
                lock_mutex: has_mutex_cbs.then_some(rust_lock_mutex),
                unlock_mutex: has_mutex_cbs.then_some(rust_unlock_mutex),
                flags: jlong_to_ck_ulong(flags),
                p_reserved,
            };
            // SAFETY: `args` is a valid `CkCInitializeArgs` for the duration of `C_Initialize`.
            unsafe { func((&raw mut args).cast::<c_void>()) }
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (p_init_args, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Finalize(Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_finalize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _p_reserved = parameters.pop_reference()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_finalize, "C_Finalize").await?;
        // SAFETY: `C_Finalize` always takes `NULL`.
        let rv = unsafe { func(ptr::null_mut()) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = receiver;
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Discovery & Info ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetInfo()Lsun/security/pkcs11/wrapper/CK_INFO;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_get_info, "C_GetInfo").await?;
        // SAFETY: `CkInfo` is a plain Cryptoki POD struct.
        let mut info: CkInfo = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a valid writable `CkInfo`.
        let rv = unsafe { func(&raw mut info) };
        check_rv(&thread, rv).await?;
        Ok(Some(new_ck_info(&thread, info).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = receiver;
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetSlotList(Z)[J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_slot_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let token_present = parameters.pop_bool()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_get_slot_list, "C_GetSlotList").await?;
        let present = CkBbool::from(token_present);
        let mut count: CkUlong = 0;
        // SAFETY: Sizing pass for `C_GetSlotList`.
        let rv = unsafe { func(present, ptr::null_mut(), &raw mut count) };
        check_rv(&thread, rv).await?;
        let n = ck_ulong_to_usize(count);
        if n == 0 {
            return Ok(Some(new_long_array(&thread, Vec::new()).await?));
        }
        let mut slots = vec![0 as CkSlotId; n];
        // SAFETY: `slots` has capacity for `count` slot IDs.
        let rv = unsafe { func(present, slots.as_mut_ptr(), &raw mut count) };
        check_rv(&thread, rv).await?;
        let actual = ck_ulong_to_usize(count).min(slots.len());
        let longs: Vec<i64> = slots
            .into_iter()
            .take(actual)
            .map(ck_ulong_to_jlong)
            .collect();
        Ok(Some(new_long_array(&thread, longs).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (token_present, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetSlotInfo(J)Lsun/security/pkcs11/wrapper/CK_SLOT_INFO;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_slot_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let slot_id = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_get_slot_info, "C_GetSlotInfo").await?;
        // SAFETY: `CkSlotInfo` is a plain Cryptoki POD struct.
        let mut info: CkSlotInfo = unsafe { std::mem::zeroed() };
        // SAFETY: Queries slot metadata into `info`.
        let rv = unsafe { func(jlong_to_ck_ulong(slot_id), &raw mut info) };
        check_rv(&thread, rv).await?;
        Ok(Some(new_ck_slot_info(&thread, info).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (slot_id, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetTokenInfo(J)Lsun/security/pkcs11/wrapper/CK_TOKEN_INFO;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_token_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let slot_id = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(&thread, module.fn_list.c_get_token_info, "C_GetTokenInfo").await?;
        // SAFETY: `CkTokenInfo` is a plain Cryptoki POD struct.
        let mut info: CkTokenInfo = unsafe { std::mem::zeroed() };
        // SAFETY: Queries token metadata into `info`.
        let rv = unsafe { func(jlong_to_ck_ulong(slot_id), &raw mut info) };
        check_rv(&thread, rv).await?;
        Ok(Some(new_ck_token_info(&thread, info).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (slot_id, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetMechanismList(J)[J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_mechanism_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let slot_id = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_get_mechanism_list,
            "C_GetMechanismList",
        )
        .await?;
        let slot = jlong_to_ck_ulong(slot_id);
        let mut count: CkUlong = 0;
        // SAFETY: Sizing pass for `C_GetMechanismList`.
        let rv = unsafe { func(slot, ptr::null_mut(), &raw mut count) };
        check_rv(&thread, rv).await?;
        let n = ck_ulong_to_usize(count);
        if n == 0 {
            return Ok(Some(new_long_array(&thread, Vec::new()).await?));
        }
        let mut mechs = vec![0 as CkUlong; n];
        // SAFETY: `mechs` has capacity for `count` mechanism IDs.
        let rv = unsafe { func(slot, mechs.as_mut_ptr(), &raw mut count) };
        check_rv(&thread, rv).await?;
        let actual = ck_ulong_to_usize(count).min(mechs.len());
        let longs: Vec<i64> = mechs
            .into_iter()
            .take(actual)
            .map(ck_ulong_to_jlong)
            .collect();
        Ok(Some(new_long_array(&thread, longs).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (slot_id, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetMechanismInfo(JJ)Lsun/security/pkcs11/wrapper/CK_MECHANISM_INFO;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_mechanism_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mech_type = parameters.pop_long()?;
    let slot_id = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn(
            &thread,
            module.fn_list.c_get_mechanism_info,
            "C_GetMechanismInfo",
        )
        .await?;
        // SAFETY: `CkMechanismInfo` is a plain Cryptoki POD struct.
        let mut info: CkMechanismInfo = unsafe { std::mem::zeroed() };
        // SAFETY: Queries mechanism capabilities into `info`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(slot_id),
                jlong_to_ck_ulong(mech_type),
                &raw mut info,
            )
        };
        check_rv(&thread, rv).await?;
        Ok(Some(new_ck_mechanism_info(&thread, info).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (mech_type, slot_id, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn provider_mutex_callbacks_serialize_native_threads() {
        let mut handle = ptr::null_mut();
        // SAFETY: The provider owns this out-pointer and destroys the mutex after both threads finish.
        assert_eq!(unsafe { rust_create_mutex(&raw mut handle) }, CKR_OK);
        assert!(!handle.is_null());
        // SAFETY: The handle is live and currently unlocked.
        assert_eq!(unsafe { rust_lock_mutex(handle) }, CKR_OK);
        let shared = AtomicPtr::new(handle);
        let (started, starting) = mpsc::channel();
        let (entered, entering) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let handle = shared.load(Ordering::Relaxed);
                started.send(()).expect("announce waiter");
                // SAFETY: The owning thread keeps the handle alive until the worker has joined.
                assert_eq!(unsafe { rust_lock_mutex(handle) }, CKR_OK);
                entered.send(()).expect("announce entry");
                // SAFETY: This thread holds the mutex.
                assert_eq!(unsafe { rust_unlock_mutex(handle) }, CKR_OK);
            });
            starting.recv().expect("waiter started");
            assert_eq!(
                entering.recv_timeout(Duration::from_millis(25)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            // SAFETY: The creating thread still owns the mutex.
            assert_eq!(unsafe { rust_unlock_mutex(handle) }, CKR_OK);
            entering
                .recv_timeout(Duration::from_secs(10))
                .expect("waiter acquired released mutex");
        });
        // SAFETY: There are no remaining owners or waiters.
        assert_eq!(unsafe { rust_destroy_mutex(handle) }, CKR_OK);
    }
}
