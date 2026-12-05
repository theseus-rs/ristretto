use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    MSIDBOPEN_READONLY, MSIHANDLE, MsiCloseHandle, MsiDatabaseOpenViewW, MsiOpenDatabaseW,
    MsiRecordGetStringW, MsiViewExecute, MsiViewFetch,
};
use windows_sys::Win32::System::LibraryLoader::UpdateResourceW;

const RT_RCDATA: *const u16 = std::ptr::without_provenance(10);

struct MsiHandleGuard(MSIHANDLE);

impl Drop for MsiHandleGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            #[expect(unsafe_code)]
            // SAFETY: `self.0` is an open MSI handle owned by this guard.
            let _ = unsafe { MsiCloseHandle(self.0) };
        }
    }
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

fn read_msi_product_code_wide_bytes(msi_path: &str) -> Option<Vec<u8>> {
    let wide_path = to_wide_null(msi_path);
    let mut db_handle: MSIHANDLE = 0;
    #[expect(unsafe_code)]
    // SAFETY: `wide_path` is a valid NUL-terminated UTF-16 string and `db_handle` is a valid
    // out-pointer.
    let status =
        unsafe { MsiOpenDatabaseW(wide_path.as_ptr(), MSIDBOPEN_READONLY, &raw mut db_handle) };
    if status != ERROR_SUCCESS || db_handle == 0 {
        return None;
    }
    let db = MsiHandleGuard(db_handle);

    let query = to_wide_null("SELECT `Value` FROM `Property` WHERE `Property` = 'ProductCode'");
    let mut view_handle: MSIHANDLE = 0;
    #[expect(unsafe_code)]
    // SAFETY: `db.0` is an open MSI database handle and `query` is NUL-terminated UTF-16.
    let status = unsafe { MsiDatabaseOpenViewW(db.0, query.as_ptr(), &raw mut view_handle) };
    if status != ERROR_SUCCESS || view_handle == 0 {
        return None;
    }
    let view = MsiHandleGuard(view_handle);

    #[expect(unsafe_code)]
    // SAFETY: `view.0` is a valid MSI view handle.
    if unsafe { MsiViewExecute(view.0, 0) } != ERROR_SUCCESS {
        return None;
    }

    let mut record_handle: MSIHANDLE = 0;
    #[expect(unsafe_code)]
    // SAFETY: `view.0` is an executed MSI view handle and `record_handle` is a valid out-pointer.
    let status = unsafe { MsiViewFetch(view.0, &raw mut record_handle) };
    if status != ERROR_SUCCESS || record_handle == 0 {
        return None;
    }
    let record = MsiHandleGuard(record_handle);

    let mut dummy = [0u16; 1];
    let mut char_count: u32 = 0;
    #[expect(unsafe_code)]
    // SAFETY: Querying required length with a 1-unit buffer and `char_count = 0` is documented by
    // `MsiRecordGetStringW`.
    let status =
        unsafe { MsiRecordGetStringW(record.0, 1, dummy.as_mut_ptr(), &raw mut char_count) };
    if status != ERROR_MORE_DATA && status != ERROR_SUCCESS {
        return None;
    }

    let required_units = usize::try_from(char_count).ok()?.checked_add(1)?;
    let mut buffer = vec![0u16; required_units];
    let mut buf_len = u32::try_from(required_units).ok()?;
    #[expect(unsafe_code)]
    // SAFETY: `buffer` holds `buf_len` UTF-16 code units including room for the NUL terminator.
    let status = unsafe { MsiRecordGetStringW(record.0, 1, buffer.as_mut_ptr(), &raw mut buf_len) };
    if status != ERROR_SUCCESS {
        return None;
    }

    let written_units = usize::try_from(buf_len).ok()?;
    let slice = buffer.get(..written_units)?;
    let mut bytes = Vec::with_capacity((written_units + 1) * 2);
    for unit in slice {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    Some(bytes)
}

#[intrinsic_method(
    "jdk/jpackage/internal/WinExeBundler.embedMSI(JLjava/lang/String;)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn embed_msi<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let jmsi_path = parameters.pop_reference()?;
    let j_resource_lock = parameters.pop_long()?;

    let Some(handle) = handle_from_long(j_resource_lock) else {
        return Ok(Some(Value::Int(1)));
    };
    let Some(path_ref) = jmsi_path else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(msi_path) = Value::Object(Some(path_ref)).as_string() else {
        return Ok(Some(Value::Int(1)));
    };

    let Some(product_code_bytes) = read_msi_product_code_wide_bytes(&msi_path) else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(msi_bytes) = std::fs::read(&msi_path) else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(msi_len) = u32::try_from(msi_bytes.len()) else {
        return Ok(Some(Value::Int(1)));
    };
    let Ok(pc_len) = u32::try_from(product_code_bytes.len()) else {
        return Ok(Some(Value::Int(1)));
    };

    let msi_name = to_wide_null("msi");
    #[expect(unsafe_code)]
    // SAFETY: `handle` is an active update resource handle, `msi_name` is NUL-terminated UTF-16,
    // and `msi_bytes` contains `msi_len` initialized bytes.
    let updated_msi = unsafe {
        UpdateResourceW(
            handle,
            RT_RCDATA,
            msi_name.as_ptr(),
            0,
            msi_bytes.as_ptr().cast(),
            msi_len,
        )
    };
    if updated_msi == 0 {
        return Ok(Some(Value::Int(1)));
    }

    let pc_name = to_wide_null("product_code");
    #[expect(unsafe_code)]
    // SAFETY: `handle` is an active update resource handle, `pc_name` is NUL-terminated UTF-16,
    // and `product_code_bytes` contains `pc_len` initialized bytes.
    let updated_pc = unsafe {
        UpdateResourceW(
            handle,
            RT_RCDATA,
            pc_name.as_ptr(),
            0,
            product_code_bytes.as_ptr().cast(),
            pc_len,
        )
    };
    let status = i32::from(updated_pc == 0);
    Ok(Some(Value::Int(status)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_embed_msi() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = embed_msi(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(1)));
        Ok(())
    }
}
