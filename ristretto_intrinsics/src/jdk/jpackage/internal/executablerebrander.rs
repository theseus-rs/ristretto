use super::pe_resources::{LANG_ENGLISH_US, build_version_info, parse_ico};
use ristretto_classfile::VersionSpecification::{Between, Equal, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::{
    BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
};

const RT_ICON: *const u16 = std::ptr::without_provenance(3);
const RT_GROUP_ICON: *const u16 = std::ptr::without_provenance(14);
const RT_VERSION: *const u16 = std::ptr::without_provenance(16);

fn make_int_resource(id: u16) -> *const u16 {
    std::ptr::without_provenance(usize::from(id))
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn handle_from_long(raw: i64) -> Option<HANDLE> {
    if raw == 0 {
        return None;
    }
    let addr = usize::try_from(raw.cast_unsigned()).ok()?;
    Some(std::ptr::with_exposed_provenance_mut(addr))
}

#[intrinsic_method(
    "jdk/jpackage/internal/ExecutableRebrander.iconSwap(JLjava/lang/String;)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn icon_swap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let icon_target = parameters.pop_reference()?;
    let resource_lock = parameters.pop_long()?;

    let Some(handle) = handle_from_long(resource_lock) else {
        return Ok(Some(Value::Int(1)));
    };
    let Some(icon_ref) = icon_target else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(icon_path) = Value::Object(Some(icon_ref)).as_string() else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(data) = std::fs::read(&icon_path) else {
        return Ok(Some(Value::Int(1)));
    };
    let Some(parsed) = parse_ico(&data) else {
        return Ok(Some(Value::Int(1)));
    };

    for (id, bytes) in &parsed.images {
        let Ok(len) = u32::try_from(bytes.len()) else {
            return Ok(Some(Value::Int(1)));
        };
        #[expect(unsafe_code)]
        // SAFETY: `handle` is an active update resource handle from `BeginUpdateResourceW` and
        // `bytes` points to `len` valid initialized bytes.
        let updated = unsafe {
            UpdateResourceW(
                handle,
                RT_ICON,
                make_int_resource(*id),
                0,
                bytes.as_ptr().cast(),
                len,
            )
        };
        if updated == 0 {
            return Ok(Some(Value::Int(1)));
        }
    }

    let Ok(group_len) = u32::try_from(parsed.group_dir.len()) else {
        return Ok(Some(Value::Int(1)));
    };
    #[expect(unsafe_code)]
    // SAFETY: `handle` is an active update resource handle and `group_dir` contains `group_len`
    // valid bytes of a `GRPICONDIR` structure.
    let updated = unsafe {
        UpdateResourceW(
            handle,
            RT_GROUP_ICON,
            make_int_resource(1),
            0,
            parsed.group_dir.as_ptr().cast(),
            group_len,
        )
    };
    let status = i32::from(updated == 0);
    Ok(Some(Value::Int(status)))
}

#[intrinsic_method(
    "jdk/jpackage/internal/ExecutableRebrander.lockResource(Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn lock_resource<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let executable = parameters.pop_reference()?;
    let Some(executable_ref) = executable else {
        return Ok(Some(Value::Long(0)));
    };
    let Ok(path) = Value::Object(Some(executable_ref)).as_string() else {
        return Ok(Some(Value::Long(0)));
    };
    let wide = to_wide_null(&path);
    #[expect(unsafe_code)]
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
    let handle = unsafe { BeginUpdateResourceW(wide.as_ptr(), 0) };
    if handle.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let handle_val = i64::try_from(handle.expose_provenance()).unwrap_or(0);
    Ok(Some(Value::Long(handle_val)))
}

#[intrinsic_method(
    "jdk/jpackage/internal/ExecutableRebrander.unlockResource(J)V",
    Between(JAVA_17, JAVA_21)
)]
pub fn unlock_resource<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let resource_lock = parameters.pop_long()?;
    if let Some(handle) = handle_from_long(resource_lock) {
        #[expect(unsafe_code)]
        // SAFETY: `handle` is an update resource handle obtained from `BeginUpdateResourceW`.
        let _ = unsafe { EndUpdateResourceW(handle, 0) };
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/jpackage/internal/ExecutableRebrander.unlockResource(J)Z",
    Equal(JAVA_25)
)]
pub fn unlock_resource_windows_v25<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let resource_lock = parameters.pop_long()?;
    let Some(handle) = handle_from_long(resource_lock) else {
        return Ok(Some(Value::from(false)));
    };
    #[expect(unsafe_code)]
    // SAFETY: `handle` is an update resource handle obtained from `BeginUpdateResourceW`.
    let succeeded = unsafe { EndUpdateResourceW(handle, 0) } != 0;
    Ok(Some(Value::from(succeeded)))
}

#[intrinsic_method(
    "jdk/jpackage/internal/ExecutableRebrander.versionSwap(J[Ljava/lang/String;)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn version_swap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let executable_properties = parameters.pop_reference()?;
    let resource_lock = parameters.pop_long()?;

    let Some(handle) = handle_from_long(resource_lock) else {
        return Ok(Some(Value::Int(1)));
    };
    let Some(props_ref) = executable_properties else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok((_, elements)) = Value::Object(Some(props_ref)).as_class_vec_ref() else {
        return Ok(Some(Value::Int(1)));
    };
    if !elements.len().is_multiple_of(2) {
        return Ok(Some(Value::Int(1)));
    }

    let mut pairs = Vec::with_capacity(elements.len() / 2);
    for [key_val, val_val] in elements.as_chunks::<2>().0 {
        let key = key_val.as_string().unwrap_or_default();
        let value = val_val.as_string().unwrap_or_default();
        pairs.push((key, value));
    }

    let Some(blob) = build_version_info(&pairs) else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(blob_len) = u32::try_from(blob.len()) else {
        return Ok(Some(Value::Int(1)));
    };

    #[expect(unsafe_code)]
    // SAFETY: `handle` is an active update resource handle and `blob` holds `blob_len` valid
    // bytes of a `VS_VERSIONINFO` resource targeting language `LANG_ENGLISH_US` (0x0409).
    let updated = unsafe {
        UpdateResourceW(
            handle,
            RT_VERSION,
            make_int_resource(1),
            LANG_ENGLISH_US,
            blob.as_ptr().cast(),
            blob_len,
        )
    };
    let status = i32::from(updated == 0);
    Ok(Some(Value::Int(status)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_icon_swap() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = icon_swap(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(1)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_lock_resource() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = lock_resource(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_unlock_resource() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = unlock_resource(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_unlock_resource_windows_v25() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = unlock_resource_windows_v25(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_version_swap() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = version_swap(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(1)));
        Ok(())
    }
}
