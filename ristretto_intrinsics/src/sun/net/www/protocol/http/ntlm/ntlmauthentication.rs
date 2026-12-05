#![expect(
    unsafe_code,
    reason = "Windows urlmon COM IInternetSecurityManager trusted-site check for NTLM"
)]

use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::{S_FALSE, S_OK};
use windows_sys::Win32::System::Com::Urlmon::{
    URLACTION_CREDENTIALS_USE, URLPOLICY_CREDENTIALS_ANONYMOUS_ONLY,
    URLPOLICY_CREDENTIALS_CONDITIONAL_PROMPT, URLPOLICY_CREDENTIALS_MUST_PROMPT_USER,
    URLPOLICY_CREDENTIALS_SILENT_LOGON_OK, URLZONE_INTRANET, URLZONE_LOCAL_MACHINE,
};
use windows_sys::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

#[repr(C)]
struct IInternetSecurityManager {
    vtbl: *const IInternetSecurityManagerVtbl,
}

#[repr(C)]
struct IInternetSecurityManagerVtbl {
    query_interface: *const c_void,
    add_ref: *const c_void,
    release: unsafe extern "system" fn(*mut IInternetSecurityManager) -> u32,
    set_security_site: *const c_void,
    get_security_site: *const c_void,
    map_url_to_zone:
        unsafe extern "system" fn(*mut IInternetSecurityManager, *const u16, *mut u32, u32) -> i32,
    get_security_id: *const c_void,
    process_url_action: unsafe extern "system" fn(
        *mut IInternetSecurityManager,
        *const u16,
        u32,
        *mut u8,
        u32,
        *mut u8,
        u32,
        u32,
        u32,
    ) -> i32,
}

type CoInternetCreateSecurityManagerFn =
    unsafe extern "system" fn(*mut c_void, *mut *mut IInternetSecurityManager, u32) -> i32;

struct UrlmonApi {
    _lib: libloading::Library,
    create_security_manager: CoInternetCreateSecurityManagerFn,
}

// SAFETY: `UrlmonApi` holds an opened `urlmon.dll` handle and an immutable exported function pointer.
unsafe impl Send for UrlmonApi {}
// SAFETY: `UrlmonApi` holds an opened `urlmon.dll` handle and an immutable exported function pointer.
unsafe impl Sync for UrlmonApi {}

static URLMON_API: OnceLock<Option<UrlmonApi>> = OnceLock::new();

fn urlmon_api() -> Option<&'static UrlmonApi> {
    URLMON_API
        .get_or_init(|| {
            // SAFETY: Dynamically loading optional Windows `urlmon.dll` (absent on Server Core).
            let lib = unsafe { libloading::Library::new("urlmon.dll").ok()? };
            // SAFETY: `CoInternetCreateSecurityManager` matches the documented Win32 COM signature.
            let create_security_manager = unsafe {
                *lib.get::<CoInternetCreateSecurityManagerFn>(b"CoInternetCreateSecurityManager\0")
                    .ok()?
            };
            Some(UrlmonApi {
                _lib: lib,
                create_security_manager,
            })
        })
        .as_ref()
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Matching `CoInitializeEx` that returned `S_OK` or `S_FALSE`.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct SecurityManagerGuard(*mut IInternetSecurityManager);

impl Drop for SecurityManagerGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releasing COM object acquired from `CoInternetCreateSecurityManager`.
            unsafe {
                ((*(*self.0).vtbl).release)(self.0);
            }
        }
    }
}

#[intrinsic_method(
    "sun/net/www/protocol/http/ntlm/NTLMAuthentication.isTrustedSite0(Ljava/lang/String;)Z",
    Any
)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Win32 COM URLZONE/size constants"
)]
pub fn is_trusted_site0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let url_ref = parameters.pop_reference()?;
    let Some(url_obj) = url_ref else {
        return Ok(Some(Value::from(false)));
    };
    let Some(api) = urlmon_api() else {
        return Ok(Some(Value::from(false)));
    };
    let url = url_obj.as_object_view()?.as_string()?;
    let mut wide_url: Vec<u16> = url.encode_utf16().collect();
    wide_url.push(0);

    // SAFETY: Initializing COM on the current thread with balanced `ComGuard`.
    let hr_com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
    let _com_guard = ComGuard(hr_com == S_OK || hr_com == S_FALSE);

    let mut mgr: *mut IInternetSecurityManager = std::ptr::null_mut();
    // SAFETY: Calling `CoInternetCreateSecurityManager` with valid output pointer.
    let hr = unsafe { (api.create_security_manager)(std::ptr::null_mut(), &raw mut mgr, 0) };
    if hr < 0 || mgr.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let _mgr_guard = SecurityManagerGuard(mgr);

    let mut policy: u32 = 0;
    // SAFETY: Calling `IInternetSecurityManager::ProcessUrlAction` via COM vtable.
    let hr_act = unsafe {
        ((*(*mgr).vtbl).process_url_action)(
            mgr,
            wide_url.as_ptr(),
            URLACTION_CREDENTIALS_USE,
            std::ptr::from_mut(&mut policy).cast::<u8>(),
            size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            0,
            0,
        )
    };
    if hr_act < 0 {
        return Ok(Some(Value::from(false)));
    }

    let trusted = match policy {
        URLPOLICY_CREDENTIALS_ANONYMOUS_ONLY | URLPOLICY_CREDENTIALS_MUST_PROMPT_USER => false,
        URLPOLICY_CREDENTIALS_SILENT_LOGON_OK => true,
        URLPOLICY_CREDENTIALS_CONDITIONAL_PROMPT => {
            let mut zone: u32 = 0;
            // SAFETY: Calling `IInternetSecurityManager::MapUrlToZone` via COM vtable.
            let hr_zone = unsafe {
                ((*(*mgr).vtbl).map_url_to_zone)(mgr, wide_url.as_ptr(), &raw mut zone, 0)
            };
            hr_zone >= 0
                && (zone == URLZONE_INTRANET as u32 || zone == URLZONE_LOCAL_MACHINE as u32)
        }
        _ => false,
    };
    Ok(Some(Value::from(trusted)))
}

#[intrinsic_method(
    "sun/net/www/protocol/http/ntlm/NTLMAuthentication.isTrustedSiteAvailable()Z",
    Any
)]
pub fn is_trusted_site_available<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(urlmon_api().is_some())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_is_trusted_site_available_and_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let avail = is_trusted_site_available(Arc::clone(&thread), Parameters::default())?;
        assert!(avail.is_some());
        let null_res = is_trusted_site0(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(null_res, Some(Value::from(false)));
        Ok(())
    }
}
