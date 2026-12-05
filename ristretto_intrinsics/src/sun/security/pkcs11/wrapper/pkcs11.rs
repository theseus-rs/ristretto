#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        unsafe_code,
        reason = "PKCS#11 wrapper intrinsics invoke native Cryptoki C function pointers"
    )
)]

#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::convert::{
    NativeMechanism, NativeTemplate, ck_attr_bytes_to_java, ck_ulong_to_jlong, ck_ulong_to_u64,
    ck_ulong_to_usize, deserialize_native_key_info, jlong_to_ck_ulong, new_byte_array, new_ck_info,
    new_ck_mechanism_info, new_ck_session_info, new_ck_slot_info, new_ck_token_info,
    new_long_array, read_input_bytes, serialize_native_key_info, signed_to_bytes,
    throw_pkcs11_runtime_exception, u64_to_ck_ulong, usize_to_ck_ulong, validate_output_bounds,
    write_output_bytes,
};
use crate::sun::security::pkcs11::convert::{new_ck_version, throw_pkcs11_exception};
use crate::sun::security::pkcs11::ffi::{
    CK_UNAVAILABLE_INFORMATION, CKR_OK, CkAttribute, CkRv, pkcs11_state,
};
#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::{
    CKA_ALWAYS_SENSITIVE, CKA_BASE, CKA_CLASS, CKA_COEFFICIENT, CKA_DECRYPT, CKA_DERIVE,
    CKA_EC_PARAMS, CKA_EC_POINT, CKA_ENCRYPT, CKA_EXPONENT_1, CKA_EXPONENT_2, CKA_EXTRACTABLE,
    CKA_KEY_TYPE, CKA_LOCAL, CKA_MODIFIABLE, CKA_MODULUS, CKA_NEVER_EXTRACTABLE, CKA_PRIME,
    CKA_PRIME_1, CKA_PRIME_2, CKA_PRIVATE, CKA_PRIVATE_EXPONENT, CKA_PUBLIC_EXPONENT,
    CKA_SENSITIVE, CKA_SIGN, CKA_SUBPRIME, CKA_TOKEN, CKA_UNWRAP, CKA_VALUE, CKA_VALUE_BITS,
    CKA_VALUE_LEN, CKA_VERIFY, CKA_WRAP, CKK_DH, CKK_DSA, CKK_EC, CKK_RSA,
    CKM_SSL3_KEY_AND_MAC_DERIVE, CKM_TLS_KEY_AND_MAC_DERIVE, CKM_TLS_PRF,
    CKM_TLS12_KEY_AND_MAC_DERIVE, CKO_PRIVATE_KEY, CKO_PUBLIC_KEY, CKO_SECRET_KEY,
    CKR_ARGUMENTS_BAD, CKR_ATTRIBUTE_SENSITIVE, CKR_ATTRIBUTE_TYPE_INVALID, CKR_BUFFER_TOO_SMALL,
    CKR_FUNCTION_FAILED, CKR_MECHANISM_PARAM_INVALID, CkAttributeType, CkBbool, CkCInitializeArgs,
    CkInfo, CkMechanismInfo, CkObjectHandle, CkSessionHandle, CkSessionInfo, CkSlotId, CkSlotInfo,
    CkTokenInfo, CkUlong, Pkcs11Module,
};
use ristretto_classfile::VersionSpecification::{Between, GreaterThan, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21};
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::FlatReference;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{IoException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread};
#[cfg(not(target_family = "wasm"))]
use std::ffi::c_void;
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

#[cfg(target_family = "wasm")]
#[expect(
    clippy::unused_async,
    reason = "matches async error-constructor helpers used by PKCS#11 intrinsics"
)]
async fn wasm_unsupported<T: Thread + 'static>(thread: &Arc<T>) -> ristretto_types::Error {
    let _ = thread;
    IoException("PKCS#11 native libraries are not supported on WebAssembly".to_string()).into()
}

async fn check_rv<T: Thread + 'static>(thread: &Arc<T>, rv: CkRv) -> Result<()> {
    if rv == CKR_OK {
        Ok(())
    } else {
        Err(throw_pkcs11_exception(thread, rv, None).await)
    }
}

fn buf_mut_ptr_or_dummy(buf: &mut [u8], dummy: &mut u8) -> *mut u8 {
    if buf.is_empty() {
        dummy
    } else {
        buf.as_mut_ptr()
    }
}

fn format_unavailable_attrs(attrs: &[CkAttribute]) -> Option<String> {
    let mut parts = Vec::new();
    for attr in attrs {
        let len = attr.ul_value_len;
        if len == CK_UNAVAILABLE_INFORMATION {
            let t = attr.type_;
            parts.push(format!("0x{t:X}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(" {}", parts.join(" ")))
    }
}

#[cfg(not(target_family = "wasm"))]
macro_rules! require_fn {
    ($thread:expr, $opt:expr, $name:literal) => {
        match $opt {
            Some(f) => f,
            None => {
                return Err(throw_pkcs11_runtime_exception(
                    $thread,
                    concat!("PKCS#11 function not supported: ", $name),
                )
                .await);
            }
        }
    };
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
) -> Result<crate::sun::security::pkcs11::ffi::CkVersion> {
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
        let func = require_fn!(&thread, module.fn_list.c_initialize, "C_Initialize");
        let rv = if p_init_args.is_null() {
            // SAFETY: Calls `C_Initialize(NULL)`.
            unsafe { func(ptr::null_mut()) }
        } else {
            let (flags, has_mutex_cbs) = {
                let obj = p_init_args.as_object_ref()?;
                let f = obj.value("flags")?.as_i64()?;
                let any_cb = !obj.value("CreateMutex")?.is_null()
                    || !obj.value("DestroyMutex")?.is_null()
                    || !obj.value("LockMutex")?.is_null()
                    || !obj.value("UnlockMutex")?.is_null();
                (f, any_cb)
            };
            let mut args = CkCInitializeArgs {
                create_mutex: has_mutex_cbs.then_some(rust_create_mutex),
                destroy_mutex: has_mutex_cbs.then_some(rust_destroy_mutex),
                lock_mutex: has_mutex_cbs.then_some(rust_lock_mutex),
                unlock_mutex: has_mutex_cbs.then_some(rust_unlock_mutex),
                flags: jlong_to_ck_ulong(flags),
                p_reserved: ptr::null_mut(),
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
        let func = require_fn!(&thread, module.fn_list.c_finalize, "C_Finalize");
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
        let func = require_fn!(&thread, module.fn_list.c_get_info, "C_GetInfo");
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
        let func = require_fn!(&thread, module.fn_list.c_get_slot_list, "C_GetSlotList");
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
        let func = require_fn!(&thread, module.fn_list.c_get_slot_info, "C_GetSlotInfo");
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
        let func = require_fn!(&thread, module.fn_list.c_get_token_info, "C_GetTokenInfo");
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
        let func = require_fn!(
            &thread,
            module.fn_list.c_get_mechanism_list,
            "C_GetMechanismList"
        );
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
        let func = require_fn!(
            &thread,
            module.fn_list.c_get_mechanism_info,
            "C_GetMechanismInfo"
        );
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

// ---- Session Management ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_OpenSession(JJLjava/lang/Object;Lsun/security/pkcs11/wrapper/CK_NOTIFY;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_open_session<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _notify = parameters.pop_reference()?;
    let _application = parameters.pop_reference()?;
    let flags = parameters.pop_long()?;
    let slot_id = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_open_session, "C_OpenSession");
        let mut h_session: CkSessionHandle = 0;
        // SAFETY: Opens a Cryptoki session on `slot_id`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(slot_id),
                jlong_to_ck_ulong(flags),
                ptr::null_mut(),
                None,
                &raw mut h_session,
            )
        };
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_session))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (flags, slot_id, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_CloseSession(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_close_session<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_close_session, "C_CloseSession");
        // SAFETY: Closes Cryptoki session `h_session`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetSessionInfo(J)Lsun/security/pkcs11/wrapper/CK_SESSION_INFO;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_session_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_get_session_info,
            "C_GetSessionInfo"
        );
        // SAFETY: `CkSessionInfo` is a plain Cryptoki POD struct.
        let mut info: CkSessionInfo = unsafe { std::mem::zeroed() };
        // SAFETY: Queries session info into `info`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), &raw mut info) };
        check_rv(&thread, rv).await?;
        Ok(Some(new_ck_session_info(&thread, info).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SessionCancel(JJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn c_session_cancel<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let Some(list30) = &module.fn_list_30 else {
            return Ok(None);
        };
        let Some(func) = list30.c_session_cancel else {
            return Ok(None);
        };
        // SAFETY: Cancels pending operations on PKCS#11 v3.0 session.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), jlong_to_ck_ulong(flags)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (flags, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetOperationState(J)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_get_operation_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_get_operation_state,
            "C_GetOperationState"
        );
        let sess = jlong_to_ck_ulong(h_session);
        let mut len: CkUlong = 0;
        // SAFETY: Sizing pass for `C_GetOperationState`.
        let rv = unsafe { func(sess, ptr::null_mut(), &raw mut len) };
        check_rv(&thread, rv).await?;
        let n = ck_ulong_to_usize(len);
        let mut buf = vec![0u8; n];
        let mut dummy = 0u8;
        // SAFETY: Copies serialized operation state into `buf`.
        let rv = unsafe {
            func(
                sess,
                buf_mut_ptr_or_dummy(&mut buf, &mut dummy),
                &raw mut len,
            )
        };
        check_rv(&thread, rv).await?;
        let actual = ck_ulong_to_usize(len).min(buf.len());
        buf.truncate(actual);
        Ok(Some(new_byte_array(&thread, &buf).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SetOperationState(J[BJJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_set_operation_state<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_auth_key = parameters.pop_long()?;
    let h_enc_key = parameters.pop_long()?;
    let op_state = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if op_state.is_null() {
        return Err(NullPointerException(Some("operationState is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_set_operation_state,
            "C_SetOperationState"
        );
        let mut bytes = signed_to_bytes(&op_state.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        // SAFETY: Restores operation state into `h_session`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut bytes, &mut dummy),
                usize_to_ck_ulong(bytes.len()),
                jlong_to_ck_ulong(h_enc_key),
                jlong_to_ck_ulong(h_auth_key),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_auth_key, h_enc_key, op_state, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Login(JJ[C)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_login<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pin = Value::Object(parameters.pop_reference()?);
    let user_type = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_login, "C_Login");
        let rv = if pin.is_null() {
            // SAFETY: Protected authentication path login (`NULL`, 0).
            unsafe {
                func(
                    jlong_to_ck_ulong(h_session),
                    jlong_to_ck_ulong(user_type),
                    ptr::null_mut(),
                    0,
                )
            }
        } else {
            let mut pin_bytes: Vec<u8> = pin
                .as_char_vec_ref()?
                .iter()
                .map(|&c| (c & 0xFF) as u8)
                .collect();
            let mut dummy = 0u8;
            // SAFETY: Passes UTF-8 PIN bytes to `C_Login`.
            let rv = unsafe {
                func(
                    jlong_to_ck_ulong(h_session),
                    jlong_to_ck_ulong(user_type),
                    buf_mut_ptr_or_dummy(&mut pin_bytes, &mut dummy),
                    usize_to_ck_ulong(pin_bytes.len()),
                )
            };
            pin_bytes.fill(0);
            rv
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (pin, user_type, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Logout(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_logout<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_logout, "C_Logout");
        // SAFETY: Logs out of Cryptoki session.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Object Management ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_CreateObject(J[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_create_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_create_object, "C_CreateObject");
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut h_obj: CkObjectHandle = 0;
        // SAFETY: `native_tmpl` pins all attribute value buffers for the duration of the call.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_obj,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_obj))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_CopyObject(JJ[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_copy_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_copy_object, "C_CopyObject");
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut h_new: CkObjectHandle = 0;
        // SAFETY: Copies `h_object` with optional attribute overrides in `native_tmpl`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                jlong_to_ck_ulong(h_object),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_new,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_new))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DestroyObject(JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_destroy_object<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_destroy_object, "C_DestroyObject");
        // SAFETY: Destroys `h_object` in `h_session`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), jlong_to_ck_ulong(h_object)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[cfg(not(target_family = "wasm"))]
type FetchedAttrs =
    std::result::Result<Vec<(CkAttributeType, Option<Vec<u8>>)>, (CkRv, Option<String>)>;

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GetAttributeValue(JJ[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)V",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::too_many_lines)]
pub async fn c_get_attribute_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if template.is_null() {
        return Ok(None);
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_get_attribute_value,
            "C_GetAttributeValue"
        );

        let elements: Vec<Value> = {
            let reference = template.as_reference()?;
            match &*reference {
                FlatReference::Array(arr) => (0..arr.len()).filter_map(|i| arr.get(i)).collect(),
                _ => return Ok(None),
            }
        };
        if elements.is_empty() {
            return Ok(None);
        }

        let attr_types: Vec<CkAttributeType> = elements
            .iter()
            .map(|elem| {
                if elem.is_null() {
                    Ok(0)
                } else {
                    Ok(jlong_to_ck_ulong(
                        elem.as_object_ref()?.value("type")?.as_i64()?,
                    ))
                }
            })
            .collect::<Result<Vec<_>>>()?;

        let fetched: FetchedAttrs = {
            let mut ck_attrs: Vec<CkAttribute> = attr_types
                .iter()
                .map(|&t| CkAttribute {
                    type_: t,
                    p_value: ptr::null_mut(),
                    ul_value_len: 0,
                })
                .collect();

            let sess = jlong_to_ck_ulong(h_session);
            let obj = jlong_to_ck_ulong(h_object);
            let count = usize_to_ck_ulong(ck_attrs.len());

            // Pass 1: query attribute byte lengths
            // SAFETY: `ck_attrs` has `count` valid entries with null `p_value`.
            let rv1 = unsafe { func(sess, obj, ck_attrs.as_mut_ptr(), count) };
            if rv1 == CKR_OK {
                // Allocate buffers and perform Pass 2
                let mut bufs: Vec<Vec<u8>> = Vec::with_capacity(ck_attrs.len());
                for attr in &mut ck_attrs {
                    let len = attr.ul_value_len;
                    if len > 0 && len != CK_UNAVAILABLE_INFORMATION {
                        let mut buf = vec![0u8; ck_ulong_to_usize(len)];
                        attr.p_value = buf.as_mut_ptr().cast::<c_void>();
                        bufs.push(buf);
                    } else {
                        attr.p_value = ptr::null_mut();
                        bufs.push(Vec::new());
                    }
                }

                // SAFETY: Each non-null `p_value` points to its owned buffer in `bufs`.
                let rv2 = unsafe { func(sess, obj, ck_attrs.as_mut_ptr(), count) };
                if rv2 == CKR_OK {
                    let mut out = Vec::with_capacity(ck_attrs.len());
                    for (attr, mut buf) in ck_attrs.into_iter().zip(bufs) {
                        let raw_len = attr.ul_value_len;
                        if raw_len == CK_UNAVAILABLE_INFORMATION {
                            buf.fill(0);
                            out.push((attr.type_, None));
                        } else {
                            let actual = ck_ulong_to_usize(raw_len).min(buf.len());
                            buf.truncate(actual);
                            out.push((attr.type_, Some(buf)));
                        }
                    }
                    Ok(out)
                } else {
                    let extra =
                        if rv2 == CKR_ATTRIBUTE_SENSITIVE || rv2 == CKR_ATTRIBUTE_TYPE_INVALID {
                            format_unavailable_attrs(&ck_attrs)
                        } else {
                            None
                        };
                    for buf in &mut bufs {
                        buf.fill(0);
                    }
                    Err((rv2, extra))
                }
            } else {
                let extra = if rv1 == CKR_ATTRIBUTE_SENSITIVE || rv1 == CKR_ATTRIBUTE_TYPE_INVALID {
                    format_unavailable_attrs(&ck_attrs)
                } else {
                    None
                };
                Err((rv1, extra))
            }
        };

        let results = match fetched {
            Ok(r) => r,
            Err((rv, extra)) => {
                return Err(throw_pkcs11_exception(&thread, rv, extra.as_deref()).await);
            }
        };

        for (elem, (attr_type, maybe_buf)) in elements.iter().zip(results) {
            if elem.is_null() {
                continue;
            }
            let java_val = match maybe_buf {
                None => Value::Object(None),
                Some(mut buf) => {
                    let val = ck_attr_bytes_to_java(&thread, attr_type, &buf).await?;
                    buf.fill(0);
                    val
                }
            };
            elem.as_object_mut()?.set_value("pValue", java_val)?;
        }
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SetAttributeValue(JJ[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_set_attribute_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_object = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_set_attribute_value,
            "C_SetAttributeValue"
        );
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        // SAFETY: Updates attributes on `h_object` using pinned buffers in `native_tmpl`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                jlong_to_ck_ulong(h_object),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_object, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_FindObjectsInit(J[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_find_objects_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_find_objects_init,
            "C_FindObjectsInit"
        );
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        // SAFETY: Initializes object search with `native_tmpl`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_FindObjects(JJ)[J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_find_objects<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max_count = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_find_objects, "C_FindObjects");
        let cap = usize::try_from(max_count.max(0)).unwrap_or(0);
        if cap == 0 {
            return Ok(Some(new_long_array(&thread, Vec::new()).await?));
        }
        let mut handles = vec![0 as CkObjectHandle; cap];
        let mut found: CkUlong = 0;
        // SAFETY: `handles` has capacity `cap`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                handles.as_mut_ptr(),
                usize_to_ck_ulong(cap),
                &raw mut found,
            )
        };
        check_rv(&thread, rv).await?;
        let n = ck_ulong_to_usize(found).min(handles.len());
        let longs: Vec<i64> = handles.into_iter().take(n).map(ck_ulong_to_jlong).collect();
        Ok(Some(new_long_array(&thread, longs).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (max_count, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_FindObjectsFinal(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_find_objects_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_find_objects_final,
            "C_FindObjectsFinal"
        );
        // SAFETY: Terminates object search on `h_session`.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Encryption & Decryption ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_EncryptInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_encrypt_init, "C_EncryptInit");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: `native_mech` pins parameter memory for the duration of `C_EncryptInit`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GCMEncryptInitWithRetry(JLsun/security/pkcs11/wrapper/CK_MECHANISM;JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_gcm_encrypt_init_with_retry<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let use_norm_ver_first = parameters.pop_bool()?;
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_encrypt_init, "C_EncryptInit");
        let sess = jlong_to_ck_ulong(h_session);
        let key = jlong_to_ck_ulong(h_key);

        let mut rv = {
            let mut native_mech = NativeMechanism::from_java(&j_mech, !use_norm_ver_first)?;
            // SAFETY: Calls `C_EncryptInit` with initial GCM struct variant.
            unsafe { func(sess, &raw mut native_mech.mech, key) }
        };
        if !use_norm_ver_first && (rv == CKR_ARGUMENTS_BAD || rv == CKR_MECHANISM_PARAM_INVALID) {
            let mut retry_mech = NativeMechanism::from_java(&j_mech, false)?;
            // SAFETY: Retries `C_EncryptInit` with normative `CkGcmParams` (with `ulIvBits`).
            rv = unsafe { func(sess, &raw mut retry_mech.mech, key) };
        }
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (use_norm_ver_first, h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Encrypt(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_encrypt, "C_Encrypt");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for the duration of `C_Encrypt`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_EncryptUpdate(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_encrypt_update, "C_EncryptUpdate");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for `C_EncryptUpdate`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_EncryptFinal(JJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_encrypt_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_encrypt_final, "C_EncryptFinal");
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_out = 0u8;
        // SAFETY: `output` remains valid for `C_EncryptFinal`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (out_len, out_ofs, out_arr, direct_out, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DecryptInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_decrypt_init, "C_DecryptInit");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: `native_mech` pins parameter memory for `C_DecryptInit`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GCMDecryptInitWithRetry(JLsun/security/pkcs11/wrapper/CK_MECHANISM;JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_gcm_decrypt_init_with_retry<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let use_norm_ver_first = parameters.pop_bool()?;
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_decrypt_init, "C_DecryptInit");
        let sess = jlong_to_ck_ulong(h_session);
        let key = jlong_to_ck_ulong(h_key);

        let mut rv = {
            let mut native_mech = NativeMechanism::from_java(&j_mech, !use_norm_ver_first)?;
            // SAFETY: Calls `C_DecryptInit` with initial GCM struct variant.
            unsafe { func(sess, &raw mut native_mech.mech, key) }
        };
        if !use_norm_ver_first && (rv == CKR_ARGUMENTS_BAD || rv == CKR_MECHANISM_PARAM_INVALID) {
            let mut retry_mech = NativeMechanism::from_java(&j_mech, false)?;
            // SAFETY: Retries `C_DecryptInit` with normative `CkGcmParams` (with `ulIvBits`).
            rv = unsafe { func(sess, &raw mut retry_mech.mech, key) };
        }
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (use_norm_ver_first, h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Decrypt(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_decrypt, "C_Decrypt");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for `C_Decrypt`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DecryptUpdate(JJ[BIIJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_decrypt_update, "C_DecryptUpdate");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: `input` and `output` remain valid for `C_DecryptUpdate`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, direct_out, in_len, in_ofs, in_arr, direct_in, h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DecryptFinal(JJ[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_decrypt_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let direct_out = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_decrypt_final, "C_DecryptFinal");
        let out_cap = validate_output_bounds(direct_out, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_out = 0u8;
        // SAFETY: `output` remains valid for `C_DecryptFinal`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            direct_out,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (out_len, out_ofs, out_arr, direct_out, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Message Digest ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_digest_init, "C_DigestInit");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Calls `C_DigestInit` with pinned mechanism parameters.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), &raw mut native_mech.mech) };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestSingle(JLsun/security/pkcs11/wrapper/CK_MECHANISM;[BII[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_single<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let digest_len = parameters.pop_int()?;
    let digest_ofs = parameters.pop_int()?;
    let digest_arr = Value::Object(parameters.pop_reference()?);
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let init_fn = require_fn!(&thread, module.fn_list.c_digest_init, "C_DigestInit");
        let digest_fn = require_fn!(&thread, module.fn_list.c_digest, "C_Digest");
        let sess = jlong_to_ck_ulong(h_session);
        let mut input = read_input_bytes(thread.as_ref(), 0, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(0, &digest_arr, digest_ofs, digest_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_digest_len = usize_to_ck_ulong(out_cap);

        {
            let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
            // SAFETY: Initializes single-shot digest operation.
            let rv = unsafe { init_fn(sess, &raw mut native_mech.mech) };
            check_rv(&thread, rv).await?;
        }

        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: Computes single-shot digest into `output`.
        let rv = unsafe {
            digest_fn(
                sess,
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_digest_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_digest_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &digest_arr,
            digest_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            digest_len, digest_ofs, digest_arr, in_len, in_ofs, in_arr, j_mech, h_session, receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestUpdate(JJ[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_digest_update, "C_DigestUpdate");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let mut dummy = 0u8;
        // SAFETY: Updates digest state with `input`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy),
                usize_to_ck_ulong(input.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (in_len, in_ofs, in_arr, direct_in, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestKey(JJ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_digest_key, "C_DigestKey");
        // SAFETY: Digests secret key `h_key` directly into active digest operation.
        let rv = unsafe { func(jlong_to_ck_ulong(h_session), jlong_to_ck_ulong(h_key)) };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DigestFinal(J[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_digest_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let digest_len = parameters.pop_int()?;
    let digest_ofs = parameters.pop_int()?;
    let digest_arr = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_digest_final, "C_DigestFinal");
        let out_cap = validate_output_bounds(0, &digest_arr, digest_ofs, digest_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_len = usize_to_ck_ulong(out_cap);
        let mut dummy = 0u8;
        // SAFETY: Finalizes active digest into `output`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy),
                &raw mut ck_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &digest_arr,
            digest_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (digest_len, digest_ofs, digest_arr, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Signing & Verification ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_sign_init, "C_SignInit");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes signing operation on `h_session`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Sign(J[B)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if data.is_null() {
        return Err(NullPointerException(Some("data is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_sign, "C_Sign");
        let mut input = signed_to_bytes(&data.as_byte_vec_ref()?);
        let mut sig = vec![0u8; 4096];
        let mut sig_len = usize_to_ck_ulong(sig.len());
        let mut dummy_in = 0u8;
        let sess = jlong_to_ck_ulong(h_session);
        // SAFETY: Signs `input` into `sig`.
        let mut rv = unsafe {
            func(
                sess,
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                sig.as_mut_ptr(),
                &raw mut sig_len,
            )
        };
        if rv == CKR_BUFFER_TOO_SMALL {
            let needed = ck_ulong_to_usize(sig_len);
            sig.resize(needed, 0);
            let mut dummy_out = 0u8;
            // SAFETY: Retries `C_Sign` with exact reported buffer size.
            rv = unsafe {
                func(
                    sess,
                    buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                    usize_to_ck_ulong(input.len()),
                    buf_mut_ptr_or_dummy(&mut sig, &mut dummy_out),
                    &raw mut sig_len,
                )
            };
        }
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(sig_len).min(sig.len());
        sig.truncate(written);
        Ok(Some(new_byte_array(&thread, &sig).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (data, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignUpdate(JJ[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_sign_update, "C_SignUpdate");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let mut dummy = 0u8;
        // SAFETY: Updates signing state with `input`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy),
                usize_to_ck_ulong(input.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (in_len, in_ofs, in_arr, direct_in, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignFinal(JI)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let expected_len = parameters.pop_int()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_sign_final, "C_SignFinal");
        let init_cap = if expected_len > 0 && expected_len < 4096 {
            usize::try_from(expected_len).unwrap_or(4096)
        } else {
            4096
        };
        let mut sig = vec![0u8; init_cap];
        let mut sig_len = usize_to_ck_ulong(sig.len());
        let sess = jlong_to_ck_ulong(h_session);
        // SAFETY: Finalizes active signature operation into `sig`.
        let mut rv = unsafe { func(sess, sig.as_mut_ptr(), &raw mut sig_len) };
        if rv == CKR_BUFFER_TOO_SMALL {
            let needed = ck_ulong_to_usize(sig_len);
            sig.resize(needed, 0);
            let mut dummy = 0u8;
            // SAFETY: Retries `C_SignFinal` with reported size.
            rv = unsafe {
                func(
                    sess,
                    buf_mut_ptr_or_dummy(&mut sig, &mut dummy),
                    &raw mut sig_len,
                )
            };
        }
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(sig_len).min(sig.len());
        sig.truncate(written);
        Ok(Some(new_byte_array(&thread, &sig).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (expected_len, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignRecoverInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_recover_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_sign_recover_init,
            "C_SignRecoverInit"
        );
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes sign-with-recovery operation.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SignRecover(J[BII[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_sign_recover<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_sign_recover, "C_SignRecover");
        let mut input = read_input_bytes(thread.as_ref(), 0, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(0, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: Signs `input` with recovery into `output`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, in_len, in_ofs, in_arr, h_session, receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_verify_init, "C_VerifyInit");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes verification operation on `h_session`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_Verify(J[B[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signature = Value::Object(parameters.pop_reference()?);
    let data = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if data.is_null() || signature.is_null() {
        return Err(NullPointerException(Some("data or signature is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_verify, "C_Verify");
        let mut input = signed_to_bytes(&data.as_byte_vec_ref()?);
        let mut sig = signed_to_bytes(&signature.as_byte_vec_ref()?);
        let mut dummy_in = 0u8;
        let mut dummy_sig = 0u8;
        // SAFETY: Verifies `sig` over `input`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut sig, &mut dummy_sig),
                usize_to_ck_ulong(sig.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (signature, data, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyUpdate(JJ[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_update<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let direct_in = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_verify_update, "C_VerifyUpdate");
        let mut input = read_input_bytes(thread.as_ref(), direct_in, &in_arr, in_ofs, in_len)?;
        let mut dummy = 0u8;
        // SAFETY: Updates verification state with `input`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy),
                usize_to_ck_ulong(input.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (in_len, in_ofs, in_arr, direct_in, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyFinal(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_final<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signature = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if signature.is_null() {
        return Err(NullPointerException(Some("signature is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_verify_final, "C_VerifyFinal");
        let mut sig = signed_to_bytes(&signature.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        // SAFETY: Finalizes active verification against `sig`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut sig, &mut dummy),
                usize_to_ck_ulong(sig.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (signature, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyRecoverInit(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_recover_init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_verify_recover_init,
            "C_VerifyRecoverInit"
        );
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        // SAFETY: Initializes verify-with-recovery operation.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_key),
            )
        };
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_VerifyRecover(J[BII[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_verify_recover<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_len = parameters.pop_int()?;
    let out_ofs = parameters.pop_int()?;
    let out_arr = Value::Object(parameters.pop_reference()?);
    let in_len = parameters.pop_int()?;
    let in_ofs = parameters.pop_int()?;
    let in_arr = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_verify_recover, "C_VerifyRecover");
        let mut input = read_input_bytes(thread.as_ref(), 0, &in_arr, in_ofs, in_len)?;
        let out_cap = validate_output_bounds(0, &out_arr, out_ofs, out_len)?;
        let mut output = vec![0u8; out_cap];
        let mut ck_out_len = usize_to_ck_ulong(out_cap);
        let mut dummy_in = 0u8;
        let mut dummy_out = 0u8;
        // SAFETY: Recovers signed message into `output`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut input, &mut dummy_in),
                usize_to_ck_ulong(input.len()),
                buf_mut_ptr_or_dummy(&mut output, &mut dummy_out),
                &raw mut ck_out_len,
            )
        };
        check_rv(&thread, rv).await?;
        let written = ck_ulong_to_usize(ck_out_len).min(output.len());
        write_output_bytes(
            thread.as_ref(),
            0,
            &out_arr,
            out_ofs,
            output.get(..written).unwrap_or(&[]),
        )?;
        Ok(Some(Value::Int(i32::try_from(written).unwrap_or(i32::MAX))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            out_len, out_ofs, out_arr, in_len, in_ofs, in_arr, h_session, receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Key Management & Native Key Serialization ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GenerateKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_generate_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_generate_key, "C_GenerateKey");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut h_key: CkObjectHandle = 0;
        // SAFETY: Generates a symmetric/secret key with pinned mechanism and template buffers.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_key,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        native_mech.write_back(&thread, &j_mech).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_key))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GenerateKeyPair(JLsun/security/pkcs11/wrapper/CK_MECHANISM;[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)[J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_generate_key_pair<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let priv_tmpl = Value::Object(parameters.pop_reference()?);
    let pub_tmpl = Value::Object(parameters.pop_reference()?);
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_generate_key_pair,
            "C_GenerateKeyPair"
        );
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_pub = NativeTemplate::from_java(&pub_tmpl)?;
        let mut native_priv = NativeTemplate::from_java(&priv_tmpl)?;
        let sess = jlong_to_ck_ulong(h_session);
        let mut h_pub: CkObjectHandle = 0;
        let mut h_priv: CkObjectHandle = 0;
        let mut rv = CKR_OK;
        // OpenJDK NSS workaround: retry up to 3 times on `CKR_FUNCTION_FAILED`.
        for _ in 0..3 {
            // SAFETY: Generates asymmetric key pair with pinned templates and mechanism.
            rv = unsafe {
                func(
                    sess,
                    &raw mut native_mech.mech,
                    native_pub.as_mut_ptr(),
                    native_pub.len(),
                    native_priv.as_mut_ptr(),
                    native_priv.len(),
                    &raw mut h_pub,
                    &raw mut h_priv,
                )
            };
            if rv != CKR_FUNCTION_FAILED {
                break;
            }
        }
        drop(native_priv);
        drop(native_pub);
        drop(native_mech);
        check_rv(&thread, rv).await?;
        let pair = vec![ck_ulong_to_jlong(h_pub), ck_ulong_to_jlong(h_priv)];
        Ok(Some(new_long_array(&thread, pair).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (priv_tmpl, pub_tmpl, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_WrapKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;JJ)[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_wrap_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_key = parameters.pop_long()?;
    let h_wrapping_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_wrap_key, "C_WrapKey");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let sess = jlong_to_ck_ulong(h_session);
        let wrap_key = jlong_to_ck_ulong(h_wrapping_key);
        let target_key = jlong_to_ck_ulong(h_key);
        let mut wrapped = vec![0u8; 4096];
        let mut wrapped_len = usize_to_ck_ulong(wrapped.len());
        // SAFETY: Wraps `target_key` under `wrap_key`.
        let mut rv = unsafe {
            func(
                sess,
                &raw mut native_mech.mech,
                wrap_key,
                target_key,
                wrapped.as_mut_ptr(),
                &raw mut wrapped_len,
            )
        };
        if rv == CKR_BUFFER_TOO_SMALL {
            let needed = ck_ulong_to_usize(wrapped_len);
            wrapped.resize(needed, 0);
            let mut dummy = 0u8;
            // SAFETY: Retries `C_WrapKey` with reported buffer length.
            rv = unsafe {
                func(
                    sess,
                    &raw mut native_mech.mech,
                    wrap_key,
                    target_key,
                    buf_mut_ptr_or_dummy(&mut wrapped, &mut dummy),
                    &raw mut wrapped_len,
                )
            };
        }
        drop(native_mech);
        check_rv(&thread, rv).await?;
        let actual = ck_ulong_to_usize(wrapped_len).min(wrapped.len());
        wrapped.truncate(actual);
        Ok(Some(new_byte_array(&thread, &wrapped).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (h_key, h_wrapping_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_UnwrapKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J[B[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_unwrap_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let wrapped_key = Value::Object(parameters.pop_reference()?);
    let h_unwrapping_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if wrapped_key.is_null() {
        return Err(NullPointerException(Some("wrappedKey is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_unwrap_key, "C_UnwrapKey");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mut wrapped = signed_to_bytes(&wrapped_key.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        let mut h_key: CkObjectHandle = 0;
        // SAFETY: Unwraps `wrapped` into a new Cryptoki key object.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_unwrapping_key),
                buf_mut_ptr_or_dummy(&mut wrapped, &mut dummy),
                usize_to_ck_ulong(wrapped.len()),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                &raw mut h_key,
            )
        };
        drop(native_tmpl);
        drop(native_mech);
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_key))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (
            template,
            wrapped_key,
            h_unwrapping_key,
            j_mech,
            h_session,
            receiver,
        );
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_DeriveKey(JLsun/security/pkcs11/wrapper/CK_MECHANISM;J[Lsun/security/pkcs11/wrapper/CK_ATTRIBUTE;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_derive_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let template = Value::Object(parameters.pop_reference()?);
    let h_base_key = parameters.pop_long()?;
    let j_mech = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_derive_key, "C_DeriveKey");
        let mut native_mech = NativeMechanism::from_java(&j_mech, false)?;
        let mut native_tmpl = NativeTemplate::from_java(&template)?;
        let mech_id = native_mech.mech.mechanism;
        let null_out_key = matches!(
            mech_id,
            CKM_SSL3_KEY_AND_MAC_DERIVE
                | CKM_TLS_KEY_AND_MAC_DERIVE
                | CKM_TLS12_KEY_AND_MAC_DERIVE
                | CKM_TLS_PRF
        );
        let mut h_key: CkObjectHandle = 0;
        let ph_key = if null_out_key {
            ptr::null_mut()
        } else {
            &raw mut h_key
        };
        // SAFETY: Derives key material with pinned mechanism and template buffers.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                &raw mut native_mech.mech,
                jlong_to_ck_ulong(h_base_key),
                native_tmpl.as_mut_ptr(),
                native_tmpl.len(),
                ph_key,
            )
        };
        drop(native_tmpl);
        check_rv(&thread, rv).await?;
        native_mech.write_back(&thread, &j_mech).await?;
        Ok(Some(Value::Long(if null_out_key {
            0
        } else {
            ck_ulong_to_jlong(h_key)
        })))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (template, h_base_key, j_mech, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[cfg(not(target_family = "wasm"))]
fn probe_single_attr(
    get_attr: unsafe extern "C" fn(
        CkSessionHandle,
        CkObjectHandle,
        *mut CkAttribute,
        CkUlong,
    ) -> CkRv,
    sess: CkSessionHandle,
    obj: CkObjectHandle,
    attr_type: CkAttributeType,
) -> Option<Vec<u8>> {
    let mut attr = CkAttribute {
        type_: attr_type,
        p_value: ptr::null_mut(),
        ul_value_len: 0,
    };
    // SAFETY: Queries byte length of single attribute.
    let rv = unsafe { get_attr(sess, obj, &raw mut attr, 1) };
    if rv != CKR_OK || attr.ul_value_len == CK_UNAVAILABLE_INFORMATION {
        return None;
    }
    let len = ck_ulong_to_usize(attr.ul_value_len);
    let mut buf = vec![0u8; len];
    if len > 0 {
        attr.p_value = buf.as_mut_ptr().cast::<c_void>();
        // SAFETY: Reads attribute value into `buf`.
        let rv = unsafe { get_attr(sess, obj, &raw mut attr, 1) };
        if rv != CKR_OK || attr.ul_value_len == CK_UNAVAILABLE_INFORMATION {
            buf.fill(0);
            return None;
        }
        buf.truncate(ck_ulong_to_usize(attr.ul_value_len).min(buf.len()));
    }
    Some(buf)
}

#[cfg(not(target_family = "wasm"))]
fn read_ck_ulong_bytes(bytes: &[u8]) -> Option<CkUlong> {
    if bytes.len() < size_of::<CkUlong>() {
        return None;
    }
    let mut val: CkUlong = 0;
    // SAFETY: `bytes.len() >= size_of::<CkUlong>()`.
    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (&raw mut val).cast::<u8>(),
            size_of::<CkUlong>(),
        );
    }
    Some(val)
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.getNativeKeyInfo(JJJLsun/security/pkcs11/wrapper/CK_MECHANISM;)[B",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::too_many_lines)]
pub async fn get_native_key_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wrapping_mech = Value::Object(parameters.pop_reference()?);
    let h_wrapping_key = parameters.pop_long()?;
    let h_key = parameters.pop_long()?;
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let get_attr = require_fn!(
            &thread,
            module.fn_list.c_get_attribute_value,
            "C_GetAttributeValue"
        );
        let sess = jlong_to_ck_ulong(h_session);
        let key = jlong_to_ck_ulong(h_key);

        let key_class = probe_single_attr(get_attr, sess, key, CKA_CLASS)
            .and_then(|b| read_ck_ulong_bytes(&b))
            .unwrap_or(CKO_SECRET_KEY);
        let key_type = probe_single_attr(get_attr, sess, key, CKA_KEY_TYPE)
            .and_then(|b| read_ck_ulong_bytes(&b))
            .unwrap_or(0);
        let sensitive = probe_single_attr(get_attr, sess, key, CKA_SENSITIVE)
            .and_then(|b| b.first().copied())
            .is_some_and(|v| v != 0);

        let mut attr_types: Vec<CkAttributeType> = vec![
            CKA_CLASS,
            CKA_KEY_TYPE,
            CKA_TOKEN,
            CKA_PRIVATE,
            CKA_MODIFIABLE,
            CKA_DERIVE,
            CKA_LOCAL,
            CKA_ENCRYPT,
            CKA_DECRYPT,
            CKA_SIGN,
            CKA_VERIFY,
            CKA_WRAP,
            CKA_UNWRAP,
            CKA_SENSITIVE,
            CKA_EXTRACTABLE,
            CKA_ALWAYS_SENSITIVE,
            CKA_NEVER_EXTRACTABLE,
        ];

        match key_class {
            CKO_SECRET_KEY => {
                attr_types.push(CKA_VALUE_LEN);
                if !sensitive {
                    attr_types.push(CKA_VALUE);
                }
            }
            CKO_PUBLIC_KEY | CKO_PRIVATE_KEY => match key_type {
                CKK_RSA => {
                    attr_types.extend_from_slice(&[CKA_MODULUS, CKA_PUBLIC_EXPONENT]);
                    if key_class == CKO_PRIVATE_KEY && !sensitive {
                        attr_types.extend_from_slice(&[
                            CKA_PRIVATE_EXPONENT,
                            CKA_PRIME_1,
                            CKA_PRIME_2,
                            CKA_EXPONENT_1,
                            CKA_EXPONENT_2,
                            CKA_COEFFICIENT,
                        ]);
                    }
                }
                CKK_DSA => {
                    attr_types.extend_from_slice(&[CKA_PRIME, CKA_SUBPRIME, CKA_BASE]);
                    if !sensitive || key_class == CKO_PUBLIC_KEY {
                        attr_types.push(CKA_VALUE);
                    }
                }
                CKK_DH => {
                    attr_types.extend_from_slice(&[CKA_PRIME, CKA_BASE, CKA_VALUE_BITS]);
                    if !sensitive || key_class == CKO_PUBLIC_KEY {
                        attr_types.push(CKA_VALUE);
                    }
                }
                CKK_EC => {
                    attr_types.push(CKA_EC_PARAMS);
                    if key_class == CKO_PUBLIC_KEY {
                        attr_types.push(CKA_EC_POINT);
                    } else if !sensitive {
                        attr_types.push(CKA_VALUE);
                    }
                }
                _ => {
                    if !sensitive {
                        attr_types.push(CKA_VALUE);
                    }
                }
            },
            _ => {}
        }

        let mut collected: Vec<(u64, Vec<u8>)> = Vec::new();
        for attr_t in attr_types {
            if let Some(val) = probe_single_attr(get_attr, sess, key, attr_t) {
                collected.push((ck_ulong_to_u64(attr_t), val));
            }
        }

        let wrapped = if sensitive {
            if h_wrapping_key == 0 || wrapping_mech.is_null() {
                return Ok(Some(Value::Object(None)));
            }
            let wrap_fn = require_fn!(&thread, module.fn_list.c_wrap_key, "C_WrapKey");
            let mut native_mech = NativeMechanism::from_java(&wrapping_mech, false)?;
            let mut buf = vec![0u8; 4096];
            let mut len = usize_to_ck_ulong(buf.len());
            // SAFETY: Wraps sensitive key under `h_wrapping_key`.
            let mut rv = unsafe {
                wrap_fn(
                    sess,
                    &raw mut native_mech.mech,
                    jlong_to_ck_ulong(h_wrapping_key),
                    key,
                    buf.as_mut_ptr(),
                    &raw mut len,
                )
            };
            if rv == CKR_BUFFER_TOO_SMALL {
                buf.resize(ck_ulong_to_usize(len), 0);
                let mut dummy = 0u8;
                // SAFETY: Retries wrap with exact buffer length.
                rv = unsafe {
                    wrap_fn(
                        sess,
                        &raw mut native_mech.mech,
                        jlong_to_ck_ulong(h_wrapping_key),
                        key,
                        buf_mut_ptr_or_dummy(&mut buf, &mut dummy),
                        &raw mut len,
                    )
                };
            }
            drop(native_mech);
            if rv != CKR_OK {
                return Ok(Some(Value::Object(None)));
            }
            buf.truncate(ck_ulong_to_usize(len).min(buf.len()));
            Some(buf)
        } else {
            None
        };

        let serialized = serialize_native_key_info(&collected, wrapped.as_deref());
        for (_, mut v) in collected {
            v.fill(0);
        }
        Ok(Some(new_byte_array(&thread, &serialized).await?))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (wrapping_mech, h_wrapping_key, h_key, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.createNativeKey(J[BJLsun/security/pkcs11/wrapper/CK_MECHANISM;)J",
    GreaterThanOrEqual(JAVA_11)
)]
#[expect(clippy::too_many_lines)]
pub async fn create_native_key<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let wrapping_mech = Value::Object(parameters.pop_reference()?);
    let h_wrapping_key = parameters.pop_long()?;
    let key_info = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if key_info.is_null() {
        return Err(NullPointerException(Some("keyInfo is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let raw_bytes = signed_to_bytes(&key_info.as_byte_vec_ref()?);
        let Some((attrs, wrapped)) = deserialize_native_key_info(&raw_bytes) else {
            return Err(throw_pkcs11_runtime_exception(
                &thread,
                "Invalid serialized native key info",
            )
            .await);
        };

        let sess = jlong_to_ck_ulong(h_session);
        let (rv, h_key) = if let Some(mut wrapped_bytes) = wrapped {
            let unwrap_fn = require_fn!(&thread, module.fn_list.c_unwrap_key, "C_UnwrapKey");
            let mut native_mech = NativeMechanism::from_java(&wrapping_mech, false)?;
            let mut owned_vals: Vec<Box<[u8]>> = Vec::new();
            let mut ck_attrs: Vec<CkAttribute> = Vec::new();
            for (attr_t_u64, val) in attrs {
                let attr_t = u64_to_ck_ulong(attr_t_u64);
                if matches!(
                    attr_t,
                    CKA_ALWAYS_SENSITIVE | CKA_NEVER_EXTRACTABLE | CKA_LOCAL
                ) {
                    continue;
                }
                let len = usize_to_ck_ulong(val.len());
                let mut boxed = val.into_boxed_slice();
                let ptr = if boxed.is_empty() {
                    ptr::null_mut()
                } else {
                    boxed.as_mut_ptr().cast::<c_void>()
                };
                owned_vals.push(boxed);
                ck_attrs.push(CkAttribute {
                    type_: attr_t,
                    p_value: ptr,
                    ul_value_len: len,
                });
            }
            let mut dummy = 0u8;
            let mut h_key: CkObjectHandle = 0;
            let tmpl_ptr = if ck_attrs.is_empty() {
                ptr::null_mut()
            } else {
                ck_attrs.as_mut_ptr()
            };
            // SAFETY: Unwraps serialized sensitive key back into `h_session`.
            let rv = unsafe {
                unwrap_fn(
                    sess,
                    &raw mut native_mech.mech,
                    jlong_to_ck_ulong(h_wrapping_key),
                    buf_mut_ptr_or_dummy(&mut wrapped_bytes, &mut dummy),
                    usize_to_ck_ulong(wrapped_bytes.len()),
                    tmpl_ptr,
                    usize_to_ck_ulong(ck_attrs.len()),
                    &raw mut h_key,
                )
            };
            for buf in &mut owned_vals {
                buf.fill(0);
            }
            (rv, h_key)
        } else {
            let create_fn = require_fn!(&thread, module.fn_list.c_create_object, "C_CreateObject");
            let mut owned_vals: Vec<Box<[u8]>> = Vec::new();
            let mut ck_attrs: Vec<CkAttribute> = Vec::new();
            for (attr_t_u64, val) in attrs {
                let attr_t = u64_to_ck_ulong(attr_t_u64);
                if matches!(
                    attr_t,
                    CKA_ALWAYS_SENSITIVE | CKA_NEVER_EXTRACTABLE | CKA_LOCAL
                ) {
                    continue;
                }
                let len = usize_to_ck_ulong(val.len());
                let mut boxed = val.into_boxed_slice();
                let ptr = if boxed.is_empty() {
                    ptr::null_mut()
                } else {
                    boxed.as_mut_ptr().cast::<c_void>()
                };
                owned_vals.push(boxed);
                ck_attrs.push(CkAttribute {
                    type_: attr_t,
                    p_value: ptr,
                    ul_value_len: len,
                });
            }
            let mut h_key: CkObjectHandle = 0;
            let tmpl_ptr = if ck_attrs.is_empty() {
                ptr::null_mut()
            } else {
                ck_attrs.as_mut_ptr()
            };
            // SAFETY: Recreates non-sensitive key object in `h_session`.
            let rv = unsafe {
                create_fn(
                    sess,
                    tmpl_ptr,
                    usize_to_ck_ulong(ck_attrs.len()),
                    &raw mut h_key,
                )
            };
            for buf in &mut owned_vals {
                buf.fill(0);
            }
            (rv, h_key)
        };
        check_rv(&thread, rv).await?;
        Ok(Some(Value::Long(ck_ulong_to_jlong(h_key))))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (wrapping_mech, h_wrapping_key, key_info, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

// ---- Random Number Generation ----

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_SeedRandom(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_seed_random<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let seed = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if seed.is_null() {
        return Err(NullPointerException(Some("seed is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(&thread, module.fn_list.c_seed_random, "C_SeedRandom");
        let mut bytes = signed_to_bytes(&seed.as_byte_vec_ref()?);
        let mut dummy = 0u8;
        // SAFETY: Mixes `bytes` into token PRNG.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf_mut_ptr_or_dummy(&mut bytes, &mut dummy),
                usize_to_ck_ulong(bytes.len()),
            )
        };
        check_rv(&thread, rv).await?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (seed, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/wrapper/PKCS11.C_GenerateRandom(J[B)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn c_generate_random<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let random_data = Value::Object(parameters.pop_reference()?);
    let h_session = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    if random_data.is_null() {
        return Err(NullPointerException(Some("randomData is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let module = get_module(&thread, &receiver).await?;
        let func = require_fn!(
            &thread,
            module.fn_list.c_generate_random,
            "C_GenerateRandom"
        );
        let len = random_data.as_byte_vec_ref()?.len();
        if len == 0 {
            return Ok(None);
        }
        let mut buf = vec![0u8; len];
        // SAFETY: Generates `len` random bytes into `buf`.
        let rv = unsafe {
            func(
                jlong_to_ck_ulong(h_session),
                buf.as_mut_ptr(),
                usize_to_ck_ulong(len),
            )
        };
        check_rv(&thread, rv).await?;
        write_output_bytes(thread.as_ref(), 0, &random_data, 0, &buf)?;
        Ok(None)
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (random_data, h_session, receiver);
        Err(wasm_unsupported(&thread).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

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
}
