use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(target_os = "windows")]
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Querying the Windows directory requires Win32 GetWindowsDirectoryW/GetSystemWindowsDirectoryW"
)]
fn query_windows_directory(is_system: bool) -> Option<String> {
    use windows_sys::Win32::System::SystemInformation::{
        GetSystemWindowsDirectoryW, GetWindowsDirectoryW,
    };

    let mut buf = vec![0u16; 260];
    let mut len = {
        let cap = u32::try_from(buf.len()).unwrap_or(260);
        // SAFETY: `buf` is a writable UTF-16 buffer of length `cap`.
        unsafe {
            if is_system {
                GetSystemWindowsDirectoryW(buf.as_mut_ptr(), cap)
            } else {
                GetWindowsDirectoryW(buf.as_mut_ptr(), cap)
            }
        }
    };
    if len == 0 {
        return None;
    }
    let len_usize = usize::try_from(len).ok()?;
    if len_usize > buf.len() {
        buf.resize(len_usize, 0);
        let cap = u32::try_from(buf.len()).ok()?;
        // SAFETY: `buf` was resized to hold `len_usize` UTF-16 code units.
        len = unsafe {
            if is_system {
                GetSystemWindowsDirectoryW(buf.as_mut_ptr(), cap)
            } else {
                GetWindowsDirectoryW(buf.as_mut_ptr(), cap)
            }
        };
        if len == 0 {
            return None;
        }
    }
    let written = usize::try_from(len).unwrap_or(0).min(buf.len());
    Some(String::from_utf16_lossy(buf.get(..written).unwrap_or(&[])))
}

#[intrinsic_method(
    "sun/security/krb5/Config.getWindowsDirectory(Z)Ljava/lang/String;",
    Any
)]
pub async fn get_windows_directory<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_system = parameters.pop_bool()?;
    #[cfg(target_os = "windows")]
    {
        match query_windows_directory(is_system) {
            Some(dir) => Ok(Some(dir.to_object(&thread).await?)),
            None => Ok(Some(Value::Object(None))),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (thread, is_system);
        Ok(Some(Value::Object(None)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_windows_directory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let user_dir =
            get_windows_directory(thread.clone(), Parameters::new(vec![Value::from(false)]))
                .await?
                .expect("user dir");
        let sys_dir = get_windows_directory(thread, Parameters::new(vec![Value::from(true)]))
            .await?
            .expect("system dir");

        #[cfg(target_os = "windows")]
        {
            let user_str = user_dir.as_string()?;
            let sys_str = sys_dir.as_string()?;
            assert!(!user_str.is_empty());
            assert!(!sys_str.is_empty());
            assert!(std::path::Path::new(&sys_str).is_dir());
        }
        #[cfg(not(target_os = "windows"))]
        {
            assert!(user_dir.is_null());
            assert!(sys_dir.is_null());
        }
        Ok(())
    }
}
