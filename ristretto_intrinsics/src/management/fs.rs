//! Shared implementation for `jdk.internal.agent.FileSystemImpl` (JDK 11+) and
//! `sun.management.FileSystemImpl` (JDK 8).

use ristretto_classloader::Value;
#[cfg(not(target_os = "windows"))]
use ristretto_types::JavaError::IoException;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result};

/// Checks whether the file at `path` is accessible only by its owner.
pub(crate) fn is_access_user_only_0(mut parameters: Parameters) -> Result<Option<Value>> {
    let path_ref = parameters.pop_reference()?;
    let Some(path_obj) = path_ref else {
        return Err(NullPointerException(Some("path is null".to_string())).into());
    };
    let path = path_obj.as_object_view()?.as_string()?;
    let user_only = platform_is_access_user_only(&path)?;
    Ok(Some(Value::from(user_only)))
}

/// Checks whether the volume containing `path` supports persistent ACL security (Windows).
#[cfg(target_os = "windows")]
pub(crate) fn is_security_supported_0(mut parameters: Parameters) -> Result<Option<Value>> {
    let path_ref = parameters.pop_reference()?;
    let Some(path_obj) = path_ref else {
        return Err(NullPointerException(Some("path is null".to_string())).into());
    };
    let path = path_obj.as_object_view()?.as_string()?;
    let supported = windows_impl::is_security_supported(&path)?;
    Ok(Some(Value::from(supported)))
}

#[cfg(unix)]
fn platform_is_access_user_only(path: &str) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = std::fs::metadata(path).map_err(|err| IoException(err.to_string()))?;
    // OpenJDK: `(st_mode & (S_IRWXG | S_IRWXO)) == 0`
    #[expect(
        clippy::verbose_bit_mask,
        reason = "POSIX octal permission mask 0o077 matches OpenJDK S_IRWXG|S_IRWXO"
    )]
    Ok((metadata.permissions().mode() & 0o077) == 0)
}

#[cfg(target_os = "windows")]
fn platform_is_access_user_only(path: &str) -> Result<bool> {
    windows_impl::is_access_user_only(path)
}

#[cfg(target_family = "wasm")]
fn platform_is_access_user_only(path: &str) -> Result<bool> {
    let _ = std::fs::metadata(path).map_err(|err| IoException(err.to_string()))?;
    Ok(true)
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use ristretto_types::JavaError::IoException;
    use ristretto_types::Result;
    use std::ffi::c_void;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID,
    };
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    struct LocalFreeGuard(PSECURITY_DESCRIPTOR);

    impl Drop for LocalFreeGuard {
        #[expect(
            unsafe_code,
            reason = "freeing Win32 security descriptor via LocalFree"
        )]
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `GetNamedSecurityInfoW`.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        let mut wide: Vec<u16> = s.encode_utf16().collect();
        wide.push(0);
        wide
    }

    #[expect(unsafe_code, reason = "Win32 GetVolumeInformationW ACL support query")]
    pub(super) fn is_security_supported(path: &str) -> Result<bool> {
        let canonical =
            std::fs::canonicalize(path).unwrap_or_else(|_| Path::new(path).to_path_buf());
        let s = canonical.to_string_lossy();
        let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
        let root = if let Some(rest) = trimmed.strip_prefix(r"UNC\") {
            // UNC\server\share\... -> \\server\share\
            let mut parts = rest.split('\\');
            match (parts.next(), parts.next()) {
                (Some(srv), Some(share)) => format!(r"\\{srv}\{share}\"),
                _ => return Err(IoException(format!("Invalid UNC path: {path}")).into()),
            }
        } else if let Some(drive) = trimmed.chars().next()
            && trimmed.as_bytes().get(1) == Some(&b':')
        {
            format!("{drive}:\\")
        } else {
            String::new()
        };
        let wide_root = if root.is_empty() {
            None
        } else {
            Some(to_wide_nul(&root))
        };
        let mut fs_flags: u32 = 0;
        // SAFETY: Valid pointers passed to `GetVolumeInformationW`.
        let ok = unsafe {
            GetVolumeInformationW(
                wide_root.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut fs_flags,
                std::ptr::null_mut(),
                0,
            )
        };
        if ok == 0 {
            return Err(IoException(format!(
                "GetVolumeInformationW failed for {path}: {}",
                std::io::Error::last_os_error()
            ))
            .into());
        }
        Ok((fs_flags & FILE_PERSISTENT_ACLS) != 0)
    }

    #[expect(
        unsafe_code,
        reason = "Win32 DACL inspection matching OpenJDK FileSystemImpl"
    )]
    pub(super) fn is_access_user_only(path: &str) -> Result<bool> {
        let wide = to_wide_nul(path);
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: Valid output pointers passed to `GetNamedSecurityInfoW`.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &raw mut owner_sid,
                std::ptr::null_mut(),
                &raw mut dacl,
                std::ptr::null_mut(),
                &raw mut sd,
            )
        };
        let _sd_guard = LocalFreeGuard(sd);
        if status != ERROR_SUCCESS {
            return Err(IoException(format!(
                "GetNamedSecurityInfoW failed for {path} (error {status})"
            ))
            .into());
        }
        // NULL DACL grants full access to Everyone.
        if dacl.is_null() || owner_sid.is_null() {
            return Ok(false);
        }
        let mut acl_size = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: `dacl` is a valid ACL owned by `sd`.
        let ok = unsafe {
            GetAclInformation(
                dacl,
                std::ptr::from_mut(&mut acl_size).cast::<c_void>(),
                u32::try_from(size_of::<ACL_SIZE_INFORMATION>()).unwrap_or(u32::MAX),
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(IoException(format!(
                "GetAclInformation failed for {path}: {}",
                std::io::Error::last_os_error()
            ))
            .into());
        }
        for idx in 0..acl_size.AceCount {
            let mut ace_ptr: *mut c_void = std::ptr::null_mut();
            // SAFETY: `idx < acl_size.AceCount`.
            if unsafe { GetAce(dacl, idx, &raw mut ace_ptr) } == 0 || ace_ptr.is_null() {
                return Err(IoException("GetAce failed".to_string()).into());
            }
            // SAFETY: Every ACE begins with an `ACE_HEADER`.
            let header = unsafe { &*ace_ptr.cast::<ACE_HEADER>() };
            if header.AceType == ACCESS_ALLOWED_ACE_TYPE {
                // SAFETY: `ACCESS_ALLOWED_ACE_TYPE` has `ACCESS_ALLOWED_ACE` layout.
                let allowed = unsafe { &*ace_ptr.cast::<ACCESS_ALLOWED_ACE>() };
                let ace_sid = std::ptr::from_ref(&allowed.SidStart)
                    .cast::<c_void>()
                    .cast_mut();
                // SAFETY: Both `ace_sid` and `owner_sid` are valid SIDs.
                if unsafe { EqualSid(ace_sid, owner_sid) } == 0 {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_is_access_user_only_errors_and_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(is_access_user_only_0(Parameters::new(vec![Value::Object(None)])).is_err());

        let missing = "/nonexistent/ristretto_mgmt_fs_test_path"
            .to_object(thread.as_ref())
            .await?;
        assert!(is_access_user_only_0(Parameters::new(vec![missing])).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = tempfile::NamedTempFile::new().expect("temp file");
            std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600))
                .expect("chmod 0600");
            let path_val = file
                .path()
                .to_string_lossy()
                .as_ref()
                .to_object(thread.as_ref())
                .await?;
            let res = is_access_user_only_0(Parameters::new(vec![path_val]))?
                .expect("bool")
                .as_bool()?;
            assert!(res);
        }
        Ok(())
    }
}
