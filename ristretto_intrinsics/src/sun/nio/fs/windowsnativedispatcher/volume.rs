use super::helpers::{last_windows_error, read_native_string};
use crate::sun::nio::fs::common::throw_windows_exception;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FormatMessage(I)Ljava/lang/String;",
    Any
)]
pub async fn format_message<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let error_code = parameters.pop_int()?;
    let message = format_win32_message(error_code)
        .unwrap_or_else(|| format!("Windows error code {error_code}"));
    let value = thread.intern_string(&message).await?;
    Ok(Some(value))
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
fn format_win32_message(code: i32) -> Option<String> {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        FORMAT_MESSAGE_FROM_SYSTEM, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
    };
    let mut buf = [0u16; 1024];
    // SAFETY: `buf` is a writable UTF-16 buffer whose exact `u16` length is passed to
    // `FormatMessageW`.
    let len = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            std::ptr::null(),
            u32::from_ne_bytes(code.to_ne_bytes()),
            0,
            buf.as_mut_ptr(),
            u32::try_from(buf.len()).unwrap_or(0),
            std::ptr::null_mut(),
        )
    };
    if len == 0 {
        return None;
    }
    let message = buf.get(..usize::try_from(len).unwrap_or(0))?;
    let s = String::from_utf16_lossy(message);
    Some(s.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(not(target_family = "windows"))]
fn format_win32_message(_code: i32) -> Option<String> {
    None
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetDiskFreeSpace0(JLsun/nio/fs/WindowsNativeDispatcher$DiskFreeSpace;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_disk_free_space0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("GetDiskFreeSpace0: null obj".to_string()))?;
    let address = parameters.pop_long()?;
    let path = read_native_string(&thread, address, "GetDiskFreeSpace0")?;
    let info = match disk_free_space(&path) {
        Ok(info) => info,
        Err(error) => return Err(throw_windows_exception(&thread, error).await),
    };
    let mut guard = obj_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError(
            "GetDiskFreeSpace0: not an object".to_string(),
        ));
    };
    obj.set_value(
        "bytesPerSector",
        Value::Long(i64::from(info.bytes_per_sector)),
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetDiskFreeSpaceEx0(JLsun/nio/fs/WindowsNativeDispatcher$DiskFreeSpace;)V",
    Any
)]
pub async fn get_disk_free_space_ex0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("GetDiskFreeSpaceEx0: null obj".to_string()))?;
    let address = parameters.pop_long()?;
    let path = read_native_string(&thread, address, "GetDiskFreeSpaceEx0")?;
    let info = match disk_free_space_ex(&path) {
        Ok(info) => info,
        Err(error) => return Err(throw_windows_exception(&thread, error).await),
    };
    let mut guard = obj_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError(
            "GetDiskFreeSpaceEx0: not an object".to_string(),
        ));
    };
    obj.set_value(
        "freeBytesAvailable",
        Value::Long(i64::try_from(info.free_to_caller).unwrap_or(i64::MAX)),
    )?;
    obj.set_value(
        "totalNumberOfBytes",
        Value::Long(i64::try_from(info.total).unwrap_or(i64::MAX)),
    )?;
    obj.set_value(
        "totalNumberOfFreeBytes",
        Value::Long(i64::try_from(info.total_free).unwrap_or(i64::MAX)),
    )?;
    Ok(None)
}

struct DiskFreeSpaceInfo {
    bytes_per_sector: u32,
}

struct DiskFreeSpaceExInfo {
    free_to_caller: u64,
    total: u64,
    total_free: u64,
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
fn disk_free_space(path: &str) -> std::result::Result<DiskFreeSpaceInfo, i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceW;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut sectors_per_cluster: u32 = 0;
    let mut bytes_per_sector: u32 = 0;
    let mut free_clusters: u32 = 0;
    let mut total_clusters: u32 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16 and all out-parameters point to valid local `u32`s.
    let ok = unsafe {
        GetDiskFreeSpaceW(
            wide.as_ptr(),
            &raw mut sectors_per_cluster,
            &raw mut bytes_per_sector,
            &raw mut free_clusters,
            &raw mut total_clusters,
        )
    };
    if ok == 0 {
        return Err(last_windows_error());
    }
    Ok(DiskFreeSpaceInfo { bytes_per_sector })
}

#[cfg(not(target_family = "windows"))]
fn disk_free_space(_path: &str) -> std::result::Result<DiskFreeSpaceInfo, i32> {
    Err(50 /* ERROR_NOT_SUPPORTED */)
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
fn disk_free_space_ex(path: &str) -> std::result::Result<DiskFreeSpaceExInfo, i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_to_caller: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16 and all out-parameters point to valid local `u64`s.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut free_to_caller,
            &raw mut total,
            &raw mut total_free,
        )
    };
    if ok == 0 {
        return Err(last_windows_error());
    }
    Ok(DiskFreeSpaceExInfo {
        free_to_caller,
        total,
        total_free,
    })
}

#[cfg(not(target_family = "windows"))]
fn disk_free_space_ex(_path: &str) -> std::result::Result<DiskFreeSpaceExInfo, i32> {
    Err(50 /* ERROR_NOT_SUPPORTED */)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetDriveType0(J)I", Any)]
pub fn get_drive_type0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let path = read_native_string(&thread, address, "GetDriveType0")?;
    Ok(Some(Value::Int(drive_type(&path))))
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
fn drive_type(path: &str) -> i32 {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 string.
    let t = unsafe { GetDriveTypeW(wide.as_ptr()) };
    i32::try_from(t).unwrap_or(0)
}

#[cfg(not(target_family = "windows"))]
fn drive_type(_path: &str) -> i32 {
    0
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetLogicalDrives()I", Any)]
pub async fn get_logical_drives<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[expect(unsafe_code)]
    // SAFETY: `GetLogicalDrives` takes no arguments and returns a drive bitmask.
    let mask = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    if mask == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(Some(Value::Int(mask.cast_signed())))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetVolumeInformation0(JLsun/nio/fs/WindowsNativeDispatcher$VolumeInformation;)V",
    Any
)]
pub async fn get_volume_information0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("GetVolumeInformation0: null obj".to_string()))?;
    let address = parameters.pop_long()?;
    let path = read_native_string(&thread, address, "GetVolumeInformation0")?;
    let info = match volume_information(&path) {
        Ok(info) => info,
        Err(error) => return Err(throw_windows_exception(&thread, error).await),
    };
    let fs_name = info.0.to_object(thread.as_ref()).await?;
    let vol_name = info.1.to_object(thread.as_ref()).await?;
    let mut guard = obj_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError(
            "GetVolumeInformation0: not an object".to_string(),
        ));
    };
    obj.set_value("fileSystemName", fs_name)?;
    obj.set_value("volumeName", vol_name)?;
    obj.set_value("volumeSerialNumber", Value::Int(info.2.cast_signed()))?;
    obj.set_value("flags", Value::Int(info.3.cast_signed()))?;
    Ok(None)
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
fn volume_information(path: &str) -> std::result::Result<(String, String, u32, u32), i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut vol_name = [0u16; 260];
    let mut fs_name = [0u16; 260];
    let mut serial: u32 = 0;
    let mut max_component: u32 = 0;
    let mut flags: u32 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16, `vol_name` and `fs_name` are writable UTF-16
    // buffers with matching capacities, and all out-parameters point to valid locals.
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            vol_name.as_mut_ptr(),
            u32::try_from(vol_name.len()).unwrap_or(0),
            &raw mut serial,
            &raw mut max_component,
            &raw mut flags,
            fs_name.as_mut_ptr(),
            u32::try_from(fs_name.len()).unwrap_or(0),
        )
    };
    if ok == 0 {
        return Err(last_windows_error());
    }
    let vol_len = vol_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(vol_name.len());
    let fs_len = fs_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(fs_name.len());
    let fs_name = fs_name.get(..fs_len).unwrap_or(&fs_name);
    let vol_name = vol_name.get(..vol_len).unwrap_or(&vol_name);
    Ok((
        String::from_utf16_lossy(fs_name),
        String::from_utf16_lossy(vol_name),
        serial,
        flags,
    ))
}

#[cfg(not(target_family = "windows"))]
fn volume_information(_path: &str) -> std::result::Result<(String, String, u32, u32), i32> {
    Err(50 /* ERROR_NOT_SUPPORTED */)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetVolumePathName0(J)Ljava/lang/String;",
    Any
)]
pub async fn get_volume_path_name0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let path = read_native_string(&thread, address, "GetVolumePathName0")?;
    let volume = match volume_path_name(&path) {
        Ok(volume) => volume,
        Err(error) => return Err(throw_windows_exception(&thread, error).await),
    };
    let value = volume.to_object(thread.as_ref()).await?;
    Ok(Some(value))
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
fn volume_path_name(path: &str) -> std::result::Result<String, i32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = [0u16; 260];
    // SAFETY: `wide` is NUL-terminated UTF-16 and `buf` is a writable UTF-16 buffer whose exact
    // length is passed to `GetVolumePathNameW`.
    let ok = unsafe {
        GetVolumePathNameW(
            wide.as_ptr(),
            buf.as_mut_ptr(),
            u32::try_from(buf.len()).unwrap_or(0),
        )
    };
    if ok == 0 {
        return Err(last_windows_error());
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(String::from_utf16_lossy(buf.get(..len).unwrap_or(&buf)))
}

#[cfg(not(target_family = "windows"))]
fn volume_path_name(_path: &str) -> std::result::Result<String, i32> {
    Err(50 /* ERROR_NOT_SUPPORTED */)
}
