use super::helpers::{
    last_windows_error, read_native_string, read_native_wide, set_windows_file_attributes,
    wide_string, write_native_structure,
};
use super::security::host_security_descriptor;
use crate::sun::nio::ch::iocp;
use crate::sun::nio::fs::common::{throw_windows_exception, windows_error_code};
use crate::sun::nio::fs::managed_files;
use bitflags::bitflags;
use portable_atomic::AtomicI64;
use ristretto_classfile::VersionSpecification::{Any, Equal, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_17, JAVA_21};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

struct CopyCancelContext {
    memory: *const ristretto_types::NativeMemory,
    address: i64,
}

#[expect(unsafe_code)]
unsafe extern "system" fn copy_progress(
    _total_file_size: i64,
    _total_bytes_transferred: i64,
    _stream_size: i64,
    _stream_bytes_transferred: i64,
    _stream_number: u32,
    _callback_reason: u32,
    _source_file: windows_sys::Win32::Foundation::HANDLE,
    _destination_file: windows_sys::Win32::Foundation::HANDLE,
    data: *const std::ffi::c_void,
) -> u32 {
    if data.is_null() {
        return windows_sys::Win32::Storage::FileSystem::PROGRESS_CONTINUE;
    }
    // SAFETY: `copy_file_ex0` passes a live `CopyCancelContext` pointer that outlives
    // `CopyFileExW`, and `data` was checked non-null above.
    let context = unsafe { &*data.cast::<CopyCancelContext>() };
    // SAFETY: `context.memory` points to the VM's `NativeMemory` borrowed for the synchronous
    // `CopyFileExW` call.
    let memory = unsafe { &*context.memory };
    if memory
        .read_i32(context.address)
        .is_some_and(|value| value != 0)
    {
        windows_sys::Win32::Storage::FileSystem::PROGRESS_CANCEL
    } else {
        windows_sys::Win32::Storage::FileSystem::PROGRESS_CONTINUE
    }
}

struct BackupContexts {
    next: AtomicI64,
    pointers: Mutex<HashMap<i64, usize>>,
}

impl Default for BackupContexts {
    fn default() -> Self {
        Self {
            next: AtomicI64::new(1),
            pointers: Mutex::new(HashMap::new()),
        }
    }
}

fn backup_contexts<V: VM + ?Sized>(vm: &V) -> Result<Arc<BackupContexts>> {
    vm.resource_manager().get_or_init(BackupContexts::default)
}

bitflags! {
    /// Windows generic access rights for `CreateFile`.
    ///
    /// See [Generic Access Rights](https://learn.microsoft.com/en-us/windows/win32/secauthz/generic-access-rights).
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct DesiredAccess: u32 {
        const GENERIC_WRITE = 0x4000_0000;
        const FILE_WRITE_ATTRIBUTES = 0x0000_0100;
        const FILE_WRITE_DATA = 0x0000_0002;
        const FILE_APPEND_DATA = 0x0000_0004;
        const FILE_WRITE_EA = 0x0000_0010;
    }
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CloseHandle(J)V", Any)]
pub async fn close_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    if !managed_files::close(vm.file_handles(), handle).await && !iocp::close_port(&*vm, handle)? {
        #[expect(unsafe_code)]
        // SAFETY: `handle` is not a managed file or IOCP port; Win32 rejects invalid handles.
        unsafe {
            use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
            let _ = CloseHandle(handle as usize as HANDLE);
        }
    }
    iocp::mark_closed(&*vm, handle);
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CreateFile0(JIIJII)J", Any)]
pub async fn create_file_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags_and_attrs = parameters.pop_int()?;
    let creation_disposition = parameters.pop_int()?;
    let security_descriptor = parameters.pop_long()?;
    let share_mode = parameters.pop_int()?;
    let desired_access = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "CreateFile0")?;
    let access = DesiredAccess::from_bits_truncate(desired_access.cast_unsigned());
    let writable = access.intersects(
        DesiredAccess::GENERIC_WRITE
            | DesiredAccess::FILE_WRITE_DATA
            | DesiredAccess::FILE_APPEND_DATA
            | DesiredAccess::FILE_WRITE_EA
            | DesiredAccess::FILE_WRITE_ATTRIBUTES,
    );
    let vm = thread.vm()?;
    let (raw_handle, error) = {
        let mut descriptor = host_security_descriptor(&*vm, security_descriptor)?;
        let security_attributes = descriptor.as_mut().map(|descriptor| {
            windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
                nLength: u32::try_from(
                    size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>(),
                )
                .unwrap_or(0),
                lpSecurityDescriptor: descriptor.pointer(),
                bInheritHandle: 0,
            }
        });
        let security_attributes_pointer = security_attributes
            .as_ref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
        #[expect(unsafe_code)]
        // SAFETY: `path` is NUL-terminated UTF-16 and `security_attributes_pointer` is null or
        // points to a live `SECURITY_ATTRIBUTES` whose descriptor stays alive across the call.
        let raw_handle = unsafe {
            windows_sys::Win32::Storage::FileSystem::CreateFileW(
                path.as_ptr(),
                desired_access.cast_unsigned(),
                share_mode.cast_unsigned(),
                security_attributes_pointer,
                creation_disposition.cast_unsigned(),
                flags_and_attrs.cast_unsigned(),
                std::ptr::null_mut(),
            )
        };
        let error = if raw_handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            last_windows_error()
        } else {
            0
        };
        (raw_handle as usize, error)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let handle = managed_files::adopt_raw_handle(vm.file_handles(), raw_handle, writable)
        .await
        .map_err(|error| InternalError(format!("CreateFile0: {error}")))?;
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CreateDirectory0(JJ)V", Any)]
pub async fn create_directory0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let sd_address = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let path = read_native_wide(&thread, address, "CreateDirectory0")?;
    let vm = thread.vm()?;
    let error = {
        let mut descriptor = host_security_descriptor(&*vm, sd_address)?;
        let security_attributes = descriptor.as_mut().map(|descriptor| {
            windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
                nLength: u32::try_from(
                    size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>(),
                )
                .unwrap_or(0),
                lpSecurityDescriptor: descriptor.pointer(),
                bInheritHandle: 0,
            }
        });
        let security_attributes_pointer = security_attributes
            .as_ref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
        #[expect(unsafe_code)]
        // SAFETY: `path` is NUL-terminated UTF-16 and `security_attributes_pointer` is null or
        // points to a live `SECURITY_ATTRIBUTES`.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::CreateDirectoryW(
                path.as_ptr(),
                security_attributes_pointer,
            )
        };
        if ok == 0 { last_windows_error() } else { 0 }
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.RemoveDirectory0(J)V", Any)]
pub async fn remove_directory0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let path = read_native_wide(&thread, address, "RemoveDirectory0")?;
    #[expect(unsafe_code)]
    // SAFETY: `path` is a NUL-terminated UTF-16 string.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::RemoveDirectoryW(path.as_ptr()) };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.DeleteFile0(J)V", Any)]
pub async fn delete_file0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let path = read_native_wide(&thread, address, "DeleteFile0")?;
    let path_string = wide_string(&path);

    // Match Windows: a file with an active memory mapping cannot be deleted (sharing
    // violation). Compare via the canonicalized path stored when the mapping was created.
    let vm = thread.vm()?;
    if let Ok(regions) = vm
        .resource_manager()
        .get_or_init(crate::java::nio::mapped_regions::MappedRegions::new)
        && let Ok(canonical) = std::fs::canonicalize(&path_string)
        && let Some(canonical_str) = canonical.to_str()
        && regions.is_path_mapped(canonical_str)
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        return Err(throw_windows_exception(&thread, ERROR_SHARING_VIOLATION).await);
    }

    #[expect(unsafe_code)]
    // SAFETY: `path` is a NUL-terminated UTF-16 string.
    let ok = unsafe { windows_sys::Win32::Storage::FileSystem::DeleteFileW(path.as_ptr()) };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CopyFileEx0(JJIJ)V", Any)]
pub async fn copy_file_ex0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cancel_address = parameters.pop_long()?;
    let flags = parameters.pop_int()?;
    let new_address = parameters.pop_long()?;
    let existing_address = parameters.pop_long()?;
    let existing = read_native_wide(&thread, existing_address, "CopyFileEx0")?;
    let new = read_native_wide(&thread, new_address, "CopyFileEx0")?;
    let vm = thread.vm()?;
    if cancel_address != 0 && vm.native_memory().read_i32(cancel_address).is_none() {
        return Err(throw_windows_exception(&thread, 998 /* ERROR_NOACCESS */).await);
    }
    let error = {
        let context = CopyCancelContext {
            memory: vm.native_memory(),
            address: cancel_address,
        };
        let (callback, context_pointer): (
            windows_sys::Win32::Storage::FileSystem::LPPROGRESS_ROUTINE,
            *const std::ffi::c_void,
        ) = if cancel_address == 0 {
            (None, std::ptr::null())
        } else {
            (Some(copy_progress), std::ptr::from_ref(&context).cast())
        };
        #[expect(unsafe_code)]
        // SAFETY: `existing` and `new` are NUL-terminated UTF-16, and `context` stays alive for
        // the synchronous `CopyFileExW` call.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::CopyFileExW(
                existing.as_ptr(),
                new.as_ptr(),
                callback,
                context_pointer,
                std::ptr::null_mut(),
                flags.cast_unsigned(),
            )
        };
        if ok == 0 { last_windows_error() } else { 0 }
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.MoveFileEx0(JJI)V", Any)]
pub async fn move_file_ex0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_int()?;
    let new_address = parameters.pop_long()?;
    let existing_address = parameters.pop_long()?;
    let existing = read_native_wide(&thread, existing_address, "MoveFileEx0")?;
    let new = read_native_wide(&thread, new_address, "MoveFileEx0")?;
    #[expect(unsafe_code)]
    // SAFETY: `existing` and `new` are NUL-terminated UTF-16 strings.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(
            existing.as_ptr(),
            new.as_ptr(),
            flags.cast_unsigned(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CreateHardLink0(JJ)V", Any)]
pub async fn create_hard_link0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let existing_file_address = parameters.pop_long()?;
    let new_file_address = parameters.pop_long()?;
    let existing = read_native_wide(&thread, existing_file_address, "CreateHardLink0")?;
    let new = read_native_wide(&thread, new_file_address, "CreateHardLink0")?;
    #[expect(unsafe_code)]
    // SAFETY: `new` and `existing` are NUL-terminated UTF-16 strings and reserved is null.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::CreateHardLinkW(
            new.as_ptr(),
            existing.as_ptr(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CreateSymbolicLink0(JJI)V", Any)]
pub async fn create_symbolic_link0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_int()?;
    let target_address = parameters.pop_long()?;
    let link_address = parameters.pop_long()?;
    let link = read_native_wide(&thread, link_address, "CreateSymbolicLink0")?;
    let target = read_native_wide(&thread, target_address, "CreateSymbolicLink0")?;
    #[expect(unsafe_code)]
    // SAFETY: `link` and `target` are NUL-terminated UTF-16 strings.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::CreateSymbolicLinkW(
            link.as_ptr(),
            target.as_ptr(),
            flags.cast_unsigned(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetFileAttributes0(J)I", Any)]
pub async fn get_file_attributes0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "GetFileAttributes0")?;
    #[expect(unsafe_code)]
    // SAFETY: `path` is a NUL-terminated UTF-16 string.
    let attributes =
        unsafe { windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(path.as_ptr()) };
    if attributes == u32::MAX {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(Some(Value::Int(attributes.cast_signed())))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetFileAttributesEx0(JJ)V", Any)]
pub async fn get_file_attributes_ex_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "GetFileAttributesEx0")?;
    let mut attributes =
        windows_sys::Win32::Storage::FileSystem::WIN32_FILE_ATTRIBUTE_DATA::default();
    #[expect(unsafe_code)]
    // SAFETY: `path` is NUL-terminated UTF-16 and `attributes` is a writable
    // `WIN32_FILE_ATTRIBUTE_DATA` matching `GetFileExInfoStandard`.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFileAttributesExW(
            path.as_ptr(),
            windows_sys::Win32::Storage::FileSystem::GetFileExInfoStandard,
            (&raw mut attributes).cast(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    write_native_structure(&*thread.vm()?, address, &attributes, "GetFileAttributesEx0")?;
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.SetFileAttributes0(JI)V", Any)]
pub async fn set_file_attributes0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let path = read_native_string(&thread, address, "SetFileAttributes0")?;
    if let Err(e) = set_windows_file_attributes(std::path::Path::new(&path), value) {
        return Err(throw_windows_exception(&thread, windows_error_code(&e)).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetFileInformationByHandle(JJ)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn get_file_information_by_handle<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_file_information_by_handle0(thread, parameters).await
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetFileInformationByHandle0(JJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn get_file_information_by_handle0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let address = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let outcome = {
        let file = vm.file_handles().get(&handle).await;
        let raw_handle = if let Some(file_handle) = file.as_ref() {
            Ok(file_handle.file.as_raw_handle() as HANDLE)
        } else if let Some(stream) = managed_files::StdioStream::from_fd(handle) {
            if stream.is_redirected(&*vm) {
                Err(Some(6))
            } else {
                stream.host_handle().map_err(|_| Some(6))
            }
        } else {
            Err(None)
        };
        match raw_handle {
            Ok(raw_handle) => {
                let mut information = BY_HANDLE_FILE_INFORMATION::default();
                #[expect(unsafe_code)]
                // SAFETY: `raw_handle` is held open for the duration of the call and `information` is a
                // writable `BY_HANDLE_FILE_INFORMATION` struct.
                let ok = unsafe { GetFileInformationByHandle(raw_handle, &raw mut information) };
                if ok == 0 {
                    Err(Some(last_windows_error()))
                } else {
                    Ok(information)
                }
            }
            Err(err) => Err(err),
        }
    };
    match outcome {
        Ok(information) => {
            write_native_structure(&*vm, address, &information, "GetFileInformationByHandle")?;
            Ok(None)
        }
        Err(Some(code)) => Err(throw_windows_exception(&thread, code).await),
        Err(None) => Err(InternalError(
            "GetFileInformationByHandle: invalid file handle".to_string(),
        )),
    }
}

/// Returns `(volume_serial_number, number_of_links, file_index)` for the given file handle.
#[expect(unsafe_code)]
pub(crate) async fn file_identity<V: VM + ?Sized>(vm: &V, fd: i64) -> Option<(u32, u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let file_handle = vm.file_handles().get(&fd).await;
    let raw_handle = if let Some(handle) = file_handle.as_ref() {
        handle.file.as_raw_handle() as HANDLE
    } else {
        let stream = managed_files::StdioStream::from_fd(fd)?;
        if stream.is_redirected(vm) {
            return None;
        }
        stream.host_handle().ok()?
    };
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain C struct where an all-zero value is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `raw_handle` is held open for the duration of the call and `info` is writable storage.
    let ok = unsafe { GetFileInformationByHandle(raw_handle, &raw mut info) };
    drop(file_handle);
    if ok == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((info.dwVolumeSerialNumber, info.nNumberOfLinks, index))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetFileSizeEx(J)J",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_file_size_ex<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    match managed_files::size(&*vm, handle).await {
        Ok(size) => Ok(Some(Value::Long(i64::try_from(size).unwrap_or(i64::MAX)))),
        Err(e) => Err(throw_windows_exception(&thread, windows_error_code(&e)).await),
    }
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.SetEndOfFile(J)V", Any)]
pub async fn set_end_of_file<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let pos = match managed_files::seek(&*vm, handle, std::io::SeekFrom::Current(0)).await {
        Ok(p) => p,
        Err(e) => return Err(throw_windows_exception(&thread, windows_error_code(&e)).await),
    };
    if let Err(e) = managed_files::set_len(&*vm, handle, pos).await {
        return Err(throw_windows_exception(&thread, windows_error_code(&e)).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.SetFileTime(JJJJ)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn set_file_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let last_write_time = parameters.pop_long()?;
    let last_access_time = parameters.pop_long()?;
    let create_time = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Err(error) = set_file_time_via_handle(
        vm.file_handles(),
        handle,
        create_time,
        last_access_time,
        last_write_time,
    )
    .await
    {
        return Err(throw_windows_exception(&thread, windows_error_code(&error)).await);
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code)]
async fn set_file_time_via_handle(
    file_handles: &ristretto_types::handles::FileHandleManager,
    fd: i64,
    create_time: i64,
    last_access_time: i64,
    last_write_time: i64,
) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{FILETIME, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::SetFileTime;
    let file_handle = managed_files::flush_and_lease(file_handles, fd)
        .await?
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "SetFileTime0: bad handle")
        })?;
    let raw_handle = file_handle.file.as_raw_handle() as HANDLE;
    let to_filetime = |value: i64| -> FILETIME {
        let v = u64::from_ne_bytes(value.to_ne_bytes());
        FILETIME {
            dwLowDateTime: u32::try_from(v & 0xFFFF_FFFF).unwrap_or(0),
            dwHighDateTime: u32::try_from(v >> 32).unwrap_or(0),
        }
    };
    let create_ft = to_filetime(create_time);
    let access_ft = to_filetime(last_access_time);
    let write_ft = to_filetime(last_write_time);
    let create_ptr = if create_time == -1 {
        std::ptr::null()
    } else {
        std::ptr::from_ref(&create_ft)
    };
    let access_ptr = if last_access_time == -1 {
        std::ptr::null()
    } else {
        std::ptr::from_ref(&access_ft)
    };
    let write_ptr = if last_write_time == -1 {
        std::ptr::null()
    } else {
        std::ptr::from_ref(&write_ft)
    };
    // SAFETY: `raw_handle` is held open by `file_handle`, and each `FILETIME` pointer is null or
    // points to a live local `FILETIME`.
    let ok = unsafe { SetFileTime(raw_handle, create_ptr, access_ptr, write_ptr) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.SetFileTime0(JJJJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn set_file_time0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let last_write_time = parameters.pop_long()?;
    let last_access_time = parameters.pop_long()?;
    let create_time = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Err(e) = set_file_time_via_handle(
        vm.file_handles(),
        handle,
        create_time,
        last_access_time,
        last_write_time,
    )
    .await
    {
        return Err(throw_windows_exception(&thread, windows_error_code(&e)).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetFullPathName0(J)Ljava/lang/String;",
    Any
)]
pub async fn get_full_path_name_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "GetFullPathName0")?;
    let mut buffer = vec![0u16; 260];
    loop {
        #[expect(unsafe_code)]
        // SAFETY: `path` is NUL-terminated UTF-16 and `buffer` has writable capacity for its length.
        let length = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFullPathNameW(
                path.as_ptr(),
                u32::try_from(buffer.len()).unwrap_or(u32::MAX),
                buffer.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        if length == 0 {
            return Err(throw_windows_exception(&thread, last_windows_error()).await);
        }
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        if length < buffer.len() {
            buffer.truncate(length);
            break;
        }
        buffer.resize(length.saturating_add(1), 0);
    }
    let full_path = String::from_utf16(&buffer)
        .map_err(|error| InternalError(format!("GetFullPathName0: {error}")))?;
    let string_value = thread.intern_string(&full_path).await?;
    Ok(Some(string_value))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetFinalPathNameByHandle(J)Ljava/lang/String;",
    Any
)]
pub async fn get_final_path_name_by_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    match final_path_name(vm.file_handles(), handle).await {
        Ok(path) => {
            let value = path.to_object(thread.as_ref()).await?;
            Ok(Some(value))
        }
        Err(code) => Err(throw_windows_exception(&thread, code).await),
    }
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
async fn final_path_name(
    file_handles: &ristretto_types::handles::FileHandleManager,
    fd: i64,
) -> std::result::Result<String, i32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let file_handle = file_handles.get(&fd).await.ok_or(6i32)?;
    let raw_handle = file_handle.file.as_raw_handle() as HANDLE;
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `raw_handle` is held open by `file_handle` and `buf` has writable capacity equal
        // to `buf.len()`.
        let needed = unsafe {
            GetFinalPathNameByHandleW(
                raw_handle,
                buf.as_mut_ptr(),
                u32::try_from(buf.len()).unwrap_or(0),
                0, /* VOLUME_NAME_DOS | FILE_NAME_NORMALIZED */
            )
        };
        if needed == 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(6);
            return Err(err);
        }
        let needed_usize = usize::try_from(needed).unwrap_or(0);
        if needed_usize >= buf.len() {
            buf.resize(needed_usize + 1, 0);
            continue;
        }
        let path = buf.get(..needed_usize).ok_or(87i32)?;
        return Ok(String::from_utf16_lossy(path));
    }
}

#[cfg(not(target_family = "windows"))]
async fn final_path_name(
    file_handles: &ristretto_types::handles::FileHandleManager,
    _fd: i64,
) -> std::result::Result<String, i32> {
    let _ = file_handles;
    Err(50 /* ERROR_NOT_SUPPORTED */)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.DeviceIoControlGetReparsePoint(JJI)V",
    Any
)]
pub async fn device_io_control_get_reparse_point<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buffer_size = parameters.pop_int()?;
    let buffer_address = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    match read_reparse_point(vm.file_handles(), handle, buffer_size).await {
        Ok(bytes) => {
            if !vm.native_memory().try_write_bytes(buffer_address, &bytes) {
                return Err(throw_windows_exception(&thread, 998 /* ERROR_NOACCESS */).await);
            }
            Ok(None)
        }
        Err(code) => Err(throw_windows_exception(&thread, code).await),
    }
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
async fn read_reparse_point(
    file_handles: &ristretto_types::handles::FileHandleManager,
    fd: i64,
    buffer_size: i32,
) -> std::result::Result<Vec<u8>, i32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    let file_handle = file_handles.get(&fd).await.ok_or(6i32)?;
    let raw_handle = file_handle.file.as_raw_handle() as HANDLE;
    let size = usize::try_from(buffer_size.max(0)).unwrap_or(0);
    if size == 0 {
        return Err(122 /* ERROR_INSUFFICIENT_BUFFER */);
    }
    let mut buf = vec![0u8; size];
    let mut bytes_returned: u32 = 0;
    // SAFETY: `raw_handle` is held open by `file_handle`, `buf` has `size` writable bytes, and
    // `bytes_returned` is a valid out-pointer.
    let ok = unsafe {
        DeviceIoControl(
            raw_handle,
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buf.as_mut_ptr().cast(),
            u32::try_from(size).unwrap_or(0),
            &raw mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(6);
        return Err(err);
    }
    buf.truncate(usize::try_from(bytes_returned).unwrap_or(0));
    Ok(buf)
}

#[cfg(not(target_family = "windows"))]
async fn read_reparse_point(
    _file_handles: &ristretto_types::handles::FileHandleManager,
    _fd: i64,
    _buffer_size: i32,
) -> std::result::Result<Vec<u8>, i32> {
    Err(4390 /* ERROR_NOT_A_REPARSE_POINT */)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.DeviceIoControlSetSparse(J)V", Any)]
pub async fn device_io_control_set_sparse<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let file = vm.file_handles().get(&handle).await.ok_or_else(|| {
        InternalError("DeviceIoControlSetSparse: invalid file handle".to_string())
    })?;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let raw_handle = file.file.as_raw_handle() as usize;
    drop(file);
    let mut returned = 0u32;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    #[expect(unsafe_code)]
    // SAFETY: `raw_handle` is from a managed file, buffers are null with zero length, and
    // `returned` is a valid out-pointer.
    let ok = unsafe {
        DeviceIoControl(
            raw_handle as HANDLE,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.BackupRead0(JJIZJLsun/nio/fs/WindowsNativeDispatcher$BackupResult;)V",
    Equal(JAVA_8)
)]
pub async fn backup_read0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("BackupRead0: null result".to_string()))?;
    let context_handle = parameters.pop_long()?;
    let abort = parameters.pop_bool()?;
    let bytes_to_read = parameters.pop_int()?;
    let buffer_address = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let file = vm
        .file_handles()
        .get(&handle)
        .await
        .ok_or_else(|| InternalError("BackupRead0: invalid file handle".to_string()))?;
    use std::os::windows::io::AsRawHandle;
    let raw_handle = file.file.as_raw_handle() as usize;
    drop(file);
    let contexts = backup_contexts(&*vm)?;
    let context = if context_handle == 0 {
        0
    } else {
        contexts
            .pointers
            .lock()
            .map_err(|_| InternalError("poisoned backup context map".to_string()))?
            .get(&context_handle)
            .copied()
            .ok_or_else(|| InternalError("BackupRead0: invalid backup context".to_string()))?
    };
    let length = usize::try_from(bytes_to_read.max(0)).unwrap_or(0);
    let mut buffer = vec![0u8; length];
    let (error, transferred, context) = {
        let mut context = context as *mut std::ffi::c_void;
        let mut transferred = 0u32;
        #[expect(unsafe_code)]
        // SAFETY: `raw_handle` is from a managed file, `buffer` has `length` writable bytes, and
        // `transferred` and `context` are valid out-pointers.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::BackupRead(
                raw_handle as windows_sys::Win32::Foundation::HANDLE,
                buffer.as_mut_ptr(),
                u32::try_from(length).unwrap_or(u32::MAX),
                &raw mut transferred,
                abort.into(),
                0,
                &raw mut context,
            )
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        (error, transferred, context as usize)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let transferred_length = usize::try_from(transferred).unwrap_or(0).min(buffer.len());
    let transferred_bytes = buffer.get(..transferred_length).ok_or_else(|| {
        InternalError("BackupRead0: transferred length exceeds buffer".to_string())
    })?;
    if transferred_length != 0
        && !vm
            .native_memory()
            .try_write_bytes(buffer_address, transferred_bytes)
    {
        return Err(InternalError(
            "BackupRead0: invalid buffer address".to_string(),
        ));
    }
    let result_context = {
        let mut pointers = contexts
            .pointers
            .lock()
            .map_err(|_| InternalError("poisoned backup context map".to_string()))?;
        if abort || context == 0 {
            if context_handle != 0 {
                pointers.remove(&context_handle);
            }
            0
        } else if context_handle != 0 {
            pointers.insert(context_handle, context);
            context_handle
        } else {
            let new_handle = contexts.next.fetch_add(1, Ordering::Relaxed);
            pointers.insert(new_handle, context);
            new_handle
        }
    };
    let mut guard = obj_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError(
            "BackupRead0: result is not an object".to_string(),
        ));
    };
    obj.set_value("bytesTransferred", Value::Int(transferred.cast_signed()))?;
    obj.set_value("context", Value::Long(result_context))?;
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.BackupSeek(JJJ)V", Equal(JAVA_8))]
pub async fn backup_seek<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context_handle = parameters.pop_long()?;
    let bytes_to_skip = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    let file = vm
        .file_handles()
        .get(&handle)
        .await
        .ok_or_else(|| InternalError("BackupSeek: invalid file handle".to_string()))?;
    use std::os::windows::io::AsRawHandle;
    let raw_handle = file.file.as_raw_handle() as usize;
    drop(file);
    let contexts = backup_contexts(&*vm)?;
    let pointer = contexts
        .pointers
        .lock()
        .map_err(|_| InternalError("poisoned backup context map".to_string()))?
        .get(&context_handle)
        .copied()
        .ok_or_else(|| InternalError("BackupSeek: invalid backup context".to_string()))?;
    let bytes = u64::from_ne_bytes(bytes_to_skip.to_ne_bytes());
    let (error, context) = {
        let mut context = pointer as *mut std::ffi::c_void;
        let mut low_seeked = 0u32;
        let mut high_seeked = 0u32;
        #[expect(unsafe_code)]
        // SAFETY: `raw_handle` is from a managed file and `low_seeked`, `high_seeked`, and
        // `context` are valid pointers.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::BackupSeek(
                raw_handle as windows_sys::Win32::Foundation::HANDLE,
                bytes as u32,
                (bytes >> 32) as u32,
                &raw mut low_seeked,
                &raw mut high_seeked,
                &raw mut context,
            )
        };
        let error = if ok == 0 { last_windows_error() } else { 0 };
        (error, context as usize)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    contexts
        .pointers
        .lock()
        .map_err(|_| InternalError("poisoned backup context map".to_string()))?
        .insert(context_handle, context);
    Ok(None)
}
