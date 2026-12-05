#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_11;
#[cfg(not(target_os = "windows"))]
use ristretto_classfile::VersionSpecification::Any;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(all(unix, not(target_family = "wasm")))]
use ristretto_classloader::Reference;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(all(unix, not(target_family = "wasm"))))]
use ristretto_types::JavaError;
#[cfg(all(unix, not(target_family = "wasm")))]
use ristretto_types::{JavaObject, VM};
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(all(unix, not(target_family = "wasm")))]
#[expect(
    unsafe_code,
    reason = "POSIX identity queries require direct libc FFI calls"
)]
mod unix_ffi {
    use std::ffi::CStr;

    #[derive(Debug)]
    pub(super) struct UnixIdentity {
        pub(super) username: Option<String>,
        pub(super) uid: i64,
        pub(super) gid: i64,
        pub(super) groups: Option<Vec<i64>>,
    }

    pub(super) fn query_unix_identity() -> UnixIdentity {
        const MAX_BUF_LEN: usize = 64 * 1024;
        // SAFETY: `getuid` is a thread-safe POSIX function with no pointer arguments.
        let user_id = unsafe { libc::getuid() };
        // SAFETY: `getgid` is a thread-safe POSIX function with no pointer arguments.
        let group_id = unsafe { libc::getgid() };

        let mut uid = i64::from(user_id);
        let mut gid = i64::from(group_id);
        let mut username = None;

        // SAFETY: `sysconf` is a thread-safe POSIX query.
        let initial_size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
        let mut buf_len = usize::try_from(initial_size)
            .ok()
            .filter(|&size| size > 0)
            .unwrap_or(1024);

        loop {
            let mut pwd: libc::passwd = // SAFETY: `libc::passwd` is a plain C struct safe to zero-initialize.
                unsafe { std::mem::zeroed() };
            let mut buf = vec![0u8; buf_len];
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: `pwd`, `buf`, and `result` are valid writable buffers for `getpwuid_r`.
            let rc = unsafe {
                libc::getpwuid_r(
                    user_id,
                    &raw mut pwd,
                    buf.as_mut_ptr().cast::<libc::c_char>(),
                    buf.len(),
                    &raw mut result,
                )
            };
            if rc == 0 {
                if !result.is_null() {
                    uid = i64::from(pwd.pw_uid);
                    gid = i64::from(pwd.pw_gid);
                    if !pwd.pw_name.is_null() {
                        // SAFETY: `pw_name` is a NUL-terminated string residing inside `buf`.
                        let name = unsafe { CStr::from_ptr(pwd.pw_name) }
                            .to_string_lossy()
                            .into_owned();
                        username = Some(name);
                    }
                }
                break;
            }
            if rc == libc::ERANGE && buf_len < MAX_BUF_LEN {
                buf_len = (buf_len * 2).min(MAX_BUF_LEN);
                continue;
            }
            break;
        }

        let groups = query_groups();

        UnixIdentity {
            username,
            uid,
            gid,
            groups,
        }
    }

    fn query_groups() -> Option<Vec<i64>> {
        // Retry once if supplementary group count changes concurrently (EINVAL).
        for _ in 0..2 {
            // SAFETY: Passing size 0 queries the supplementary group count without writing.
            let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
            if count < 0 {
                return None;
            }
            let Ok(count_usize) = usize::try_from(count) else {
                return None;
            };
            if count_usize == 0 {
                return Some(Vec::new());
            }
            let mut gids = vec![0 as libc::gid_t; count_usize];
            // SAFETY: `gids` has space for `count` `gid_t` entries.
            let written = unsafe { libc::getgroups(count, gids.as_mut_ptr()) };
            if written >= 0 {
                let written_usize = usize::try_from(written).unwrap_or(0).min(gids.len());
                let groups = gids
                    .into_iter()
                    .take(written_usize)
                    .map(i64::from)
                    .collect();
                return Some(groups);
            }
        }
        None
    }
}

#[cfg(not(target_os = "windows"))]
#[intrinsic_method("com/sun/security/auth/module/UnixSystem.getUnixInfo()V", Any)]
pub async fn get_unix_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(all(unix, not(target_family = "wasm")))]
    {
        let receiver = parameters.pop()?;
        let identity = unix_ffi::query_unix_identity();

        let username_value = match identity.username {
            Some(name) => name.to_object(&thread).await?,
            None => Value::Object(None),
        };
        let groups_value = match identity.groups {
            Some(groups) => {
                let vm = thread.vm()?;
                Value::try_new_object_async(vm.garbage_collector(), Reference::from(groups)).await?
            }
            None => Value::Object(None),
        };

        let mut object = receiver.as_object_mut()?;
        object.set_value("username", username_value)?;
        object.set_value("uid", Value::Long(identity.uid))?;
        object.set_value("gid", Value::Long(identity.gid))?;
        object.set_value("groups", groups_value)?;
        Ok(None)
    }
    #[cfg(not(all(unix, not(target_family = "wasm"))))]
    {
        let _receiver = parameters.pop().ok();
        let _ = thread;
        Err(JavaError::UnsatisfiedLinkError(
            "com.sun.security.auth.module.UnixSystem.getUnixInfo()V".to_string(),
        )
        .into())
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "com/sun/security/auth/module/UnixSystem.getUnixInfo()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_unix_info_windows_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _receiver = parameters.pop().ok();
    Err(JavaError::UnsatisfiedLinkError(
        "com.sun.security.auth.module.UnixSystem.getUnixInfo()V".to_string(),
    )
    .into())
}

#[cfg(all(test, unix, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[cfg(all(unix, not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_get_unix_info_live_java25() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let system = vm
            .object(
                "com/sun/security/auth/module/UnixSystem",
                "",
                &[] as &[Value],
            )
            .await?;
        let object = system.as_object_ref()?;
        let uid = object.value("uid")?.as_i64()?;
        let gid = object.value("gid")?.as_i64()?;
        let identity = unix_ffi::query_unix_identity();
        assert_eq!(uid, identity.uid);
        assert_eq!(gid, identity.gid);
        if let Some(expected_name) = identity.username {
            assert_eq!(object.value("username")?.as_string()?, expected_name);
        }
        let groups = object.value("groups")?;
        if let Some(expected_groups) = identity.groups {
            assert_eq!(&*groups.as_long_vec_ref()?, expected_groups.as_slice());
        }
        Ok(())
    }

    #[cfg(all(unix, not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_get_unix_info_live_java8() -> Result<()> {
        let (vm, _thread) = crate::test::java8_thread().await?;
        let system = vm
            .object(
                "com/sun/security/auth/module/UnixSystem",
                "",
                &[] as &[Value],
            )
            .await?;
        let object = system.as_object_ref()?;
        let identity = unix_ffi::query_unix_identity();
        assert_eq!(object.value("uid")?.as_i64()?, identity.uid);
        assert_eq!(object.value("gid")?.as_i64()?, identity.gid);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_unix_info_windows_ge_v11() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_unix_info_windows_ge_v11(thread, Parameters::default());
        assert_eq!(
            "com.sun.security.auth.module.UnixSystem.getUnixInfo()V",
            result.unwrap_err().to_string()
        );
    }
}
