#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_8;
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_os = "windows"))]
use ristretto_types::JavaError;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Windows JAAS NTSystem queries require direct Win32 token and SID FFI calls"
)]
mod windows_ffi {
    use ristretto_types::{Result, Thread, VM};
    use std::ptr;
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, HLOCAL, LocalFree, TRUE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{
        DuplicateToken, GetTokenInformation, LookupAccountNameW, LookupAccountSidW, PSID,
        SID_NAME_USE, SecurityImpersonation, TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_PRIMARY_GROUP,
        TOKEN_QUERY, TOKEN_USER, TokenGroups, TokenPrimaryGroup, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
    };

    #[derive(Debug, Default)]
    struct DuplicatedTokens {
        handles: Mutex<Vec<usize>>,
    }

    impl Drop for DuplicatedTokens {
        fn drop(&mut self) {
            if let Ok(mut handles) = self.handles.lock() {
                for handle in handles.drain(..) {
                    if handle != 0 {
                        // SAFETY: Each stored handle was returned by `DuplicateToken` and owned by this VM.
                        unsafe {
                            let _ = CloseHandle(handle as HANDLE);
                        }
                    }
                }
            }
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was acquired via `OpenThreadToken` or `OpenProcessToken`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    #[derive(Debug, Default)]
    pub(super) struct NtIdentity {
        pub(super) user_name: Option<String>,
        pub(super) domain: Option<String>,
        pub(super) domain_sid: Option<String>,
        pub(super) user_sid: Option<String>,
        pub(super) primary_group_id: Option<String>,
        pub(super) group_ids: Option<Vec<String>>,
    }

    fn open_current_token(access: u32) -> Option<OwnedHandle> {
        let mut token: HANDLE = ptr::null_mut();
        // SAFETY: `GetCurrentThread` returns a pseudo-handle; `token` is a valid out-pointer.
        let ok = unsafe { OpenThreadToken(GetCurrentThread(), access, TRUE, &raw mut token) };
        if ok != FALSE && !token.is_null() {
            return Some(OwnedHandle(token));
        }
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `token` is a valid out-pointer.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), access, &raw mut token) };
        if ok != FALSE && !token.is_null() {
            return Some(OwnedHandle(token));
        }
        None
    }

    /// Queries a `GetTokenInformation` buffer in place without copying so embedded `PSID` pointers
    /// pointing into the same allocation remain valid for the lifetime of the returned buffer.
    fn get_token_info(token: HANDLE, info_class: i32) -> Option<(Vec<usize>, usize)> {
        let mut required: u32 = 0;
        // SAFETY: Querying buffer size with a null pointer is documented Win32 usage.
        let _ = unsafe {
            GetTokenInformation(token, info_class, ptr::null_mut(), 0, &raw mut required)
        };
        if required == 0 {
            return None;
        }
        let len = usize::try_from(required).ok()?;
        // Ensure pointer alignment for structs such as TOKEN_USER / TOKEN_GROUPS.
        let word_count = len.div_ceil(size_of::<usize>());
        let mut words = vec![0usize; word_count];
        let byte_len = u32::try_from(words.len() * size_of::<usize>()).ok()?;
        // SAFETY: `words` provides an aligned writable buffer of at least `required` bytes.
        let ok = unsafe {
            GetTokenInformation(
                token,
                info_class,
                words.as_mut_ptr().cast(),
                byte_len,
                &raw mut required,
            )
        };
        if ok == FALSE {
            return None;
        }
        let out_len = usize::try_from(required)
            .ok()?
            .min(words.len() * size_of::<usize>());
        Some((words, out_len))
    }

    fn sid_to_string(sid: PSID) -> Option<String> {
        if sid.is_null() {
            return None;
        }
        let mut wide_ptr: *mut u16 = ptr::null_mut();
        // SAFETY: `sid` is a valid Windows SID pointer and `wide_ptr` receives a LocalAlloc string.
        let ok = unsafe { ConvertSidToStringSidW(sid, &raw mut wide_ptr) };
        if ok == FALSE || wide_ptr.is_null() {
            return None;
        }
        let result = wide_ptr_to_string(wide_ptr);
        // SAFETY: `wide_ptr` was allocated by `ConvertSidToStringSidW` and must be freed with `LocalFree`.
        unsafe {
            let _ = LocalFree(wide_ptr as HLOCAL);
        }
        Some(result)
    }

    fn wide_ptr_to_string(ptr: *const u16) -> String {
        let mut len = 0usize;
        // SAFETY: `ptr` points to a NUL-terminated UTF-16 string.
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            String::from_utf16_lossy(slice)
        }
    }

    fn lookup_account_sid(sid: PSID) -> Option<(String, String)> {
        if sid.is_null() {
            return None;
        }
        let mut name_len: u32 = 0;
        let mut domain_len: u32 = 0;
        let mut sid_use: SID_NAME_USE = 0;
        // SAFETY: Sizing call with null output buffers.
        let _ = unsafe {
            LookupAccountSidW(
                ptr::null(),
                sid,
                ptr::null_mut(),
                &raw mut name_len,
                ptr::null_mut(),
                &raw mut domain_len,
                &raw mut sid_use,
            )
        };
        if name_len == 0 && domain_len == 0 {
            return None;
        }
        let mut name_buf = vec![0u16; usize::try_from(name_len).ok()?.max(1)];
        let mut domain_buf = vec![0u16; usize::try_from(domain_len).ok()?.max(1)];
        let mut actual_name_len = u32::try_from(name_buf.len()).ok()?;
        let mut actual_domain_len = u32::try_from(domain_buf.len()).ok()?;
        // SAFETY: Both buffers are sized according to the preceding sizing call.
        let ok = unsafe {
            LookupAccountSidW(
                ptr::null(),
                sid,
                name_buf.as_mut_ptr(),
                &raw mut actual_name_len,
                domain_buf.as_mut_ptr(),
                &raw mut actual_domain_len,
                &raw mut sid_use,
            )
        };
        if ok == FALSE {
            return None;
        }
        let name_end = usize::try_from(actual_name_len)
            .unwrap_or(0)
            .min(name_buf.len());
        let domain_end = usize::try_from(actual_domain_len)
            .unwrap_or(0)
            .min(domain_buf.len());
        let name = String::from_utf16_lossy(name_buf.get(..name_end).unwrap_or(&[]));
        let domain = String::from_utf16_lossy(domain_buf.get(..domain_end).unwrap_or(&[]));
        Some((name, domain))
    }

    fn lookup_domain_sid(domain: &str) -> Option<String> {
        if domain.is_empty() {
            return None;
        }
        let domain_wide: Vec<u16> = domain.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sid_len: u32 = 0;
        let mut ref_domain_len: u32 = 0;
        let mut sid_use: SID_NAME_USE = 0;
        // SAFETY: Sizing call with null output buffers.
        let _ = unsafe {
            LookupAccountNameW(
                ptr::null(),
                domain_wide.as_ptr(),
                ptr::null_mut(),
                &raw mut sid_len,
                ptr::null_mut(),
                &raw mut ref_domain_len,
                &raw mut sid_use,
            )
        };
        if sid_len == 0 {
            return None;
        }
        let mut sid_buf = vec![0u8; usize::try_from(sid_len).ok()?];
        let mut ref_domain_buf = vec![0u16; usize::try_from(ref_domain_len).ok()?.max(1)];
        let mut actual_ref_len = u32::try_from(ref_domain_buf.len()).ok()?;
        // SAFETY: `sid_buf` and `ref_domain_buf` are sized according to the sizing call.
        let ok = unsafe {
            LookupAccountNameW(
                ptr::null(),
                domain_wide.as_ptr(),
                sid_buf.as_mut_ptr().cast(),
                &raw mut sid_len,
                ref_domain_buf.as_mut_ptr(),
                &raw mut actual_ref_len,
                &raw mut sid_use,
            )
        };
        if ok == FALSE {
            return None;
        }
        sid_to_string(sid_buf.as_mut_ptr().cast())
    }

    pub(super) fn query_nt_identity() -> NtIdentity {
        let Some(token) = open_current_token(TOKEN_QUERY) else {
            return NtIdentity::default();
        };
        let mut identity = NtIdentity::default();

        if let Some((buf, buf_len)) = get_token_info(token.0, TokenUser)
            && buf_len >= size_of::<TOKEN_USER>()
        {
            // SAFETY: `buf` contains a valid `TOKEN_USER` whose `Sid` points into `buf`.
            let user = unsafe { ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_USER>()) };
            identity.user_sid = sid_to_string(user.User.Sid);
            if let Some((user_name, domain)) = lookup_account_sid(user.User.Sid) {
                identity.domain_sid = lookup_domain_sid(&domain);
                identity.user_name = Some(user_name);
                identity.domain = Some(domain);
            }
        }

        if let Some((buf, buf_len)) = get_token_info(token.0, TokenPrimaryGroup)
            && buf_len >= size_of::<TOKEN_PRIMARY_GROUP>()
        {
            // SAFETY: `buf` contains a valid `TOKEN_PRIMARY_GROUP` whose `PrimaryGroup` points into `buf`.
            let primary =
                unsafe { ptr::read_unaligned(buf.as_ptr().cast::<TOKEN_PRIMARY_GROUP>()) };
            identity.primary_group_id = sid_to_string(primary.PrimaryGroup);
        }

        if let Some((buf, buf_len)) = get_token_info(token.0, TokenGroups)
            && buf_len >= size_of::<TOKEN_GROUPS>()
        {
            let base = buf.as_ptr().cast::<u8>();
            // SAFETY: `buf` starts with `TOKEN_GROUPS` followed by `GroupCount` `SID_AND_ATTRIBUTES`.
            let groups_header = unsafe { ptr::read_unaligned(base.cast::<TOKEN_GROUPS>()) };
            let count = usize::try_from(groups_header.GroupCount).unwrap_or(0);
            if count > 0 {
                let groups_offset = std::mem::offset_of!(TOKEN_GROUPS, Groups);
                let elem_size = size_of::<windows_sys::Win32::Security::SID_AND_ATTRIBUTES>();
                let mut sids = Vec::with_capacity(count);
                for index in 0..count {
                    let Some(offset) = index
                        .checked_mul(elem_size)
                        .and_then(|bytes| groups_offset.checked_add(bytes))
                    else {
                        break;
                    };
                    if offset + elem_size > buf_len {
                        break;
                    }
                    // SAFETY: Bounds were verified above; unaligned read avoids alignment UB.
                    let entry = unsafe {
                        ptr::read_unaligned(
                            base.add(offset)
                                .cast::<windows_sys::Win32::Security::SID_AND_ATTRIBUTES>(),
                        )
                    };
                    if let Some(sid_str) = sid_to_string(entry.Sid) {
                        sids.push(sid_str);
                    }
                }
                if !sids.is_empty() {
                    identity.group_ids = Some(sids);
                }
            }
        }

        identity
    }

    pub(super) fn duplicate_impersonation_token<T: Thread + 'static>(thread: &T) -> Result<i64> {
        let Some(token) = open_current_token(TOKEN_DUPLICATE) else {
            return Ok(0);
        };
        let mut duplicated: HANDLE = ptr::null_mut();
        // SAFETY: `token.0` is an open handle with `TOKEN_DUPLICATE` access.
        let ok = unsafe { DuplicateToken(token.0, SecurityImpersonation, &raw mut duplicated) };
        if ok == FALSE || duplicated.is_null() {
            return Ok(0);
        }
        let raw_usize = duplicated as usize;
        let state: Arc<DuplicatedTokens> = thread
            .vm()?
            .resource_manager()
            .get_or_init(DuplicatedTokens::default)?;
        if let Ok(mut handles) = state.handles.lock() {
            handles.push(raw_usize);
        }
        Ok(u64::try_from(raw_usize).unwrap_or(0).cast_signed())
    }
}

#[cfg(target_os = "windows")]
async fn get_current_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use ristretto_classloader::Reference;
    use ristretto_types::{JavaObject, VM};

    let _debug = parameters.pop_bool()?;
    let receiver = parameters.pop()?;
    let identity = windows_ffi::query_nt_identity();

    let user_name = match identity.user_name {
        Some(value) => value.to_object(&thread).await?,
        None => Value::Object(None),
    };
    let domain = match identity.domain {
        Some(value) => value.to_object(&thread).await?,
        None => Value::Object(None),
    };
    let domain_sid = match identity.domain_sid {
        Some(value) => value.to_object(&thread).await?,
        None => Value::Object(None),
    };
    let user_sid = match identity.user_sid {
        Some(value) => value.to_object(&thread).await?,
        None => Value::Object(None),
    };
    let primary_group_id = match identity.primary_group_id {
        Some(value) => value.to_object(&thread).await?,
        None => Value::Object(None),
    };
    let group_ids = match identity.group_ids {
        Some(ids) => {
            let mut elements = Vec::with_capacity(ids.len());
            for id in ids {
                elements.push(id.to_object(&thread).await?);
            }
            let array_class = thread.class("[Ljava/lang/String;").await?;
            let reference = Reference::try_from((array_class, elements))?;
            let vm = thread.vm()?;
            Value::try_new_object_async(vm.garbage_collector(), reference).await?
        }
        None => Value::Object(None),
    };

    let mut object = receiver.as_object_mut()?;
    object.set_value("userName", user_name)?;
    object.set_value("domain", domain)?;
    object.set_value("domainSID", domain_sid)?;
    object.set_value("userSID", user_sid)?;
    object.set_value("primaryGroupID", primary_group_id)?;
    object.set_value("groupIDs", group_ids)?;
    Ok(None)
}

#[cfg(target_os = "windows")]
fn get_impersonation_token_impl<T: Thread + 'static>(
    thread: &T,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _receiver = parameters.pop()?;
    let token = windows_ffi::duplicate_impersonation_token(thread)?;
    Ok(Some(Value::Long(token)))
}

#[intrinsic_method(
    "com/sun/security/auth/module/NTSystem.getCurrent(Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_current<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "windows")]
    {
        get_current_impl(thread, parameters).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut parameters = parameters;
        let _debug = parameters.pop_bool()?;
        let _receiver = parameters.pop().ok();
        let _ = thread;
        Err(JavaError::UnsatisfiedLinkError(
            "com.sun.security.auth.module.NTSystem.getCurrent(Z)V".to_string(),
        )
        .into())
    }
}

#[intrinsic_method(
    "com/sun/security/auth/module/NTSystem.getImpersonationToken0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_impersonation_token_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "windows")]
    {
        get_impersonation_token_impl(thread.as_ref(), parameters)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut parameters = parameters;
        let _receiver = parameters.pop().ok();
        let _ = thread;
        Err(JavaError::UnsatisfiedLinkError(
            "com.sun.security.auth.module.NTSystem.getImpersonationToken0()J".to_string(),
        )
        .into())
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method("com/sun/security/auth/module/NTSystem.getCurrent(Z)V", Equal(JAVA_8))]
pub async fn get_current_windows_v8<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_current_impl(thread, parameters).await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "com/sun/security/auth/module/NTSystem.getImpersonationToken0()J",
    Equal(JAVA_8)
)]
pub fn get_impersonation_token0_windows_v8<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_impersonation_token_impl(thread.as_ref(), parameters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn test_get_current_non_windows() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_current(thread, Parameters::new(vec![Value::from(false)])).await;
        assert_eq!(
            "com.sun.security.auth.module.NTSystem.getCurrent(Z)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[tokio::test]
    async fn test_get_impersonation_token_0_non_windows() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_impersonation_token_0(thread, Parameters::default());
        assert_eq!(
            "com.sun.security.auth.module.NTSystem.getImpersonationToken0()J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_nt_system_live_java25() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let system = vm
            .object("com/sun/security/auth/module/NTSystem", "", &[] as &[Value])
            .await?;
        let object = system.as_object_ref()?;
        let user_name = object.value("userName")?.as_string()?;
        assert!(!user_name.is_empty());
        let user_sid = object.value("userSID")?.as_string()?;
        assert!(
            user_sid.starts_with("S-1-"),
            "unexpected userSID: {user_sid}"
        );
        let primary_group = object.value("primaryGroupID")?.as_string()?;
        assert!(
            primary_group.starts_with("S-1-"),
            "unexpected primaryGroupID: {primary_group}"
        );
        drop(object);
        let token = get_impersonation_token_0(thread, Parameters::new(vec![system]))?
            .expect("impersonation token")
            .as_i64()?;
        assert_ne!(token, 0);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_nt_system_live_java8() -> Result<()> {
        let (vm, _thread) = crate::test::java8_thread().await?;
        let system = vm
            .object("com/sun/security/auth/module/NTSystem", "", &[] as &[Value])
            .await?;
        let object = system.as_object_ref()?;
        let user_sid = object.value("userSID")?.as_string()?;
        assert!(
            user_sid.starts_with("S-1-"),
            "unexpected userSID: {user_sid}"
        );
        Ok(())
    }
}
