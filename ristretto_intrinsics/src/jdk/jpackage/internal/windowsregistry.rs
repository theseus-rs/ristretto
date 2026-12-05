use super::pe_resources::paths_equal_windows;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, RegCloseKey, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW,
};

/// `WindowsRegistry.HKEY_LOCAL_MACHINE` constant value in `OpenJDK` (`1`).
const JPACKAGE_HKEY_LOCAL_MACHINE: i32 = 1;
const MAX_REGISTRY_NAME_CHARS: usize = 65_536;

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn map_root_key(key: i32) -> Option<HKEY> {
    match key {
        JPACKAGE_HKEY_LOCAL_MACHINE => Some(HKEY_LOCAL_MACHINE),
        _ => None,
    }
}

fn hkey_from_long(raw: i64) -> Option<HKEY> {
    if raw == 0 {
        return None;
    }
    let addr = usize::try_from(raw.cast_unsigned()).ok()?;
    Some(ptr::with_exposed_provenance_mut(addr))
}

fn resolve_long_path(path: &str) -> String {
    let wide = to_wide_null(path);
    #[expect(unsafe_code)]
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string; querying required length with a
    // null destination buffer and zero length is documented by `GetLongPathNameW`.
    let required = unsafe { GetLongPathNameW(wide.as_ptr(), ptr::null_mut(), 0) };
    if required == 0 {
        return path.to_string();
    }
    let Ok(buf_len) = usize::try_from(required) else {
        return path.to_string();
    };
    let mut buffer = vec![0u16; buf_len];
    #[expect(unsafe_code)]
    // SAFETY: `buffer` has capacity `required` UTF-16 code units.
    let written = unsafe { GetLongPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), required) };
    if written == 0 || written >= required {
        return path.to_string();
    }
    let Ok(written_len) = usize::try_from(written) else {
        return path.to_string();
    };
    buffer
        .get(..written_len)
        .map_or_else(|| path.to_string(), String::from_utf16_lossy)
}

#[intrinsic_method(
    "jdk/jpackage/internal/WindowsRegistry.closeRegistryKey(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn close_registry_key<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let l_key = parameters.pop_long()?;
    if let Some(hkey) = hkey_from_long(l_key) {
        #[expect(unsafe_code)]
        // SAFETY: `hkey` was opened via `RegOpenKeyExW`.
        let _ = unsafe { RegCloseKey(hkey) };
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/jpackage/internal/WindowsRegistry.comparePaths(Ljava/lang/String;Ljava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn compare_paths<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_path2 = parameters.pop_reference()?;
    let j_path1 = parameters.pop_reference()?;
    let (Some(ref1), Some(ref2)) = (j_path1, j_path2) else {
        return Ok(Some(Value::from(false)));
    };
    let (Ok(path1), Ok(path2)) = (
        Value::Object(Some(ref1)).as_string(),
        Value::Object(Some(ref2)).as_string(),
    ) else {
        return Ok(Some(Value::from(false)));
    };
    let long1 = resolve_long_path(&path1);
    let long2 = resolve_long_path(&path2);
    Ok(Some(Value::from(paths_equal_windows(&long1, &long2))))
}

#[intrinsic_method(
    "jdk/jpackage/internal/WindowsRegistry.enumRegistryValue(JI)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn enum_registry_value<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_index = parameters.pop_int()?;
    let l_key = parameters.pop_long()?;

    let Some(hkey) = hkey_from_long(l_key) else {
        return Ok(Some(Value::Object(None)));
    };
    let Ok(index) = u32::try_from(j_index) else {
        return Ok(Some(Value::Object(None)));
    };

    let mut capacity = 256usize;
    loop {
        let mut name_buf = vec![0u16; capacity];
        let Ok(mut name_len) = u32::try_from(capacity) else {
            return Ok(Some(Value::Object(None)));
        };
        #[expect(unsafe_code)]
        // SAFETY: `hkey` is an open registry handle and `name_buf` has `name_len` UTF-16 elements.
        let status = unsafe {
            RegEnumValueW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &raw mut name_len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status == ERROR_SUCCESS {
            let Ok(len) = usize::try_from(name_len) else {
                return Ok(Some(Value::Object(None)));
            };
            let Some(slice) = name_buf.get(..len) else {
                return Ok(Some(Value::Object(None)));
            };
            let name = String::from_utf16_lossy(slice);
            let value = name.to_object(&thread).await?;
            return Ok(Some(value));
        }
        if status == ERROR_MORE_DATA && capacity < MAX_REGISTRY_NAME_CHARS {
            capacity = (capacity * 2).min(MAX_REGISTRY_NAME_CHARS);
            continue;
        }
        return Ok(Some(Value::Object(None)));
    }
}

#[intrinsic_method(
    "jdk/jpackage/internal/WindowsRegistry.openRegistryKey(ILjava/lang/String;)J",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn open_registry_key<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_sub_key = parameters.pop_reference()?;
    let key = parameters.pop_int()?;

    let Some(root) = map_root_key(key) else {
        return Ok(Some(Value::Long(0)));
    };
    let Some(sub_key_ref) = j_sub_key else {
        return Ok(Some(Value::Long(0)));
    };
    let Ok(sub_key) = Value::Object(Some(sub_key_ref)).as_string() else {
        return Ok(Some(Value::Long(0)));
    };
    let wide_sub_key = to_wide_null(&sub_key);
    let mut out_key: HKEY = ptr::null_mut();
    #[expect(unsafe_code)]
    // SAFETY: `wide_sub_key` is NUL-terminated and `out_key` is a valid out-pointer.
    let status =
        unsafe { RegOpenKeyExW(root, wide_sub_key.as_ptr(), 0, KEY_READ, &raw mut out_key) };
    if status != ERROR_SUCCESS || out_key.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let handle = i64::try_from(out_key.expose_provenance()).unwrap_or(0);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "jdk/jpackage/internal/WindowsRegistry.readDwordValue(ILjava/lang/String;Ljava/lang/String;I)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn read_dword_value<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_value = parameters.pop_int()?;
    let j_value = parameters.pop_reference()?;
    let j_sub_key = parameters.pop_reference()?;
    let key = parameters.pop_int()?;

    let Some(root) = map_root_key(key) else {
        return Ok(Some(Value::Int(default_value)));
    };
    let (Some(sub_key_ref), Some(value_ref)) = (j_sub_key, j_value) else {
        return Ok(Some(Value::Int(default_value)));
    };
    let (Ok(sub_key), Ok(value_name)) = (
        Value::Object(Some(sub_key_ref)).as_string(),
        Value::Object(Some(value_ref)).as_string(),
    ) else {
        return Ok(Some(Value::Int(default_value)));
    };

    let wide_sub_key = to_wide_null(&sub_key);
    let mut hkey: HKEY = ptr::null_mut();
    #[expect(unsafe_code)]
    // SAFETY: `wide_sub_key` is NUL-terminated and `hkey` is a valid out-pointer.
    let open_status =
        unsafe { RegOpenKeyExW(root, wide_sub_key.as_ptr(), 0, KEY_READ, &raw mut hkey) };
    if open_status != ERROR_SUCCESS || hkey.is_null() {
        return Ok(Some(Value::Int(default_value)));
    }

    let wide_value = to_wide_null(&value_name);
    let mut reg_type: u32 = 0;
    let mut data = [0u8; 4];
    let mut data_size: u32 = 4;
    #[expect(unsafe_code)]
    // SAFETY: `hkey` is an open registry handle, `wide_value` is NUL-terminated, and `data` has
    // length `data_size` (4 bytes).
    let query_status = unsafe {
        RegQueryValueExW(
            hkey,
            wide_value.as_ptr(),
            ptr::null(),
            &raw mut reg_type,
            data.as_mut_ptr(),
            &raw mut data_size,
        )
    };
    #[expect(unsafe_code)]
    // SAFETY: `hkey` was successfully opened by `RegOpenKeyExW`.
    let _ = unsafe { RegCloseKey(hkey) };

    if query_status == ERROR_SUCCESS && reg_type == REG_DWORD && data_size == 4 {
        Ok(Some(Value::Int(i32::from_le_bytes(data))))
    } else {
        Ok(Some(Value::Int(default_value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close_registry_key() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = close_registry_key(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_compare_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = compare_paths(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_enum_registry_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            enum_registry_value(thread, Parameters::new(vec![Value::Long(0), Value::Int(0)]))
                .await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_open_registry_key() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = open_registry_key(
            thread,
            Parameters::new(vec![Value::Int(0), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_read_dword_value() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = read_dword_value(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(42),
            ]),
        )?;
        assert_eq!(result, Some(Value::Int(42)));
        Ok(())
    }
}
