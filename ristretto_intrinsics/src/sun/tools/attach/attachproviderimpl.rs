use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{JavaObject, Parameters, Result};
use std::sync::Arc;
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE};
use windows_sys::Win32::Storage::FileSystem::{GetTempPathW, GetVolumeInformationW};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModules, EnumProcesses, GetModuleBaseNameW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
};

#[intrinsic_method(
    "sun/tools/attach/AttachProviderImpl.enumProcesses([II)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn enum_processes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max = parameters.pop_int()?;
    let Some(arr_obj) = parameters.pop_reference()? else {
        return Ok(Some(Value::Int(0)));
    };
    let Ok(max_u) = usize::try_from(max) else {
        return Ok(Some(Value::Int(0)));
    };
    if max_u == 0 {
        return Ok(Some(Value::Int(0)));
    }

    let mut guard = arr_obj.as_reference_mut()?;
    let FlatReferenceMut::IntArray(slice) = &mut guard else {
        return Ok(Some(Value::Int(0)));
    };
    let cap = max_u.min(slice.len());
    if cap == 0 {
        return Ok(Some(Value::Int(0)));
    }
    let mut pids = vec![0u32; cap];
    let cb = u32::try_from(cap.saturating_mul(std::mem::size_of::<u32>())).unwrap_or(u32::MAX);
    let mut bytes_returned = 0u32;
    #[expect(
        unsafe_code,
        reason = "enumerate Windows process IDs via EnumProcesses"
    )]
    // SAFETY: `pids` holds `cap` writable `u32` entries (`cb` bytes).
    let ok = unsafe { EnumProcesses(pids.as_mut_ptr(), cb, &raw mut bytes_returned) };
    if ok == 0 {
        return Ok(Some(Value::Int(0)));
    }
    let count = (bytes_returned as usize / std::mem::size_of::<u32>()).min(cap);
    for (dst, &pid) in slice.iter_mut().zip(pids.iter().take(count)) {
        *dst = pid.cast_signed();
    }
    Ok(Some(Value::Int(i32::try_from(count).unwrap_or(i32::MAX))))
}

#[intrinsic_method(
    "sun/tools/attach/AttachProviderImpl.isLibraryLoadedByProcess(Ljava/lang/String;I)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn is_library_loaded_by_process<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let process_id = parameters.pop_int()?;
    let Some(lib_obj) = parameters.pop_reference()? else {
        return Ok(Some(Value::from(false)));
    };
    if process_id <= 0 {
        return Ok(Some(Value::from(false)));
    }
    let lib_name = lib_obj.as_object_view()?.as_string()?;
    let pid_u32 = process_id.cast_unsigned();
    #[expect(
        unsafe_code,
        reason = "check current process ID for jvm.dll self-discovery"
    )]
    // SAFETY: `GetCurrentProcessId` is a lock-free Win32 query.
    let current_pid = unsafe { GetCurrentProcessId() };
    if pid_u32 == current_pid && lib_name.eq_ignore_ascii_case("jvm.dll") {
        return Ok(Some(Value::from(true)));
    }

    #[expect(unsafe_code, reason = "inspect loaded modules of Windows process")]
    // SAFETY: `OpenProcess` with read/query permissions and immediate `CloseHandle`.
    let found = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid_u32);
        if handle.is_null() {
            return Ok(Some(Value::from(false)));
        }
        let mut mods: Vec<HMODULE> = vec![std::ptr::null_mut(); 256];
        let mut needed = 0u32;
        let mut matched = false;
        let mut cap_bytes =
            u32::try_from(mods.len() * std::mem::size_of::<HMODULE>()).unwrap_or(u32::MAX);
        if EnumProcessModules(handle, mods.as_mut_ptr(), cap_bytes, &raw mut needed) != 0 {
            if needed > cap_bytes {
                let new_len = (needed as usize) / std::mem::size_of::<HMODULE>() + 1;
                mods.resize(new_len, std::ptr::null_mut());
                cap_bytes =
                    u32::try_from(mods.len() * std::mem::size_of::<HMODULE>()).unwrap_or(u32::MAX);
                let _ = EnumProcessModules(handle, mods.as_mut_ptr(), cap_bytes, &raw mut needed);
            }
            let count = (needed as usize / std::mem::size_of::<HMODULE>()).min(mods.len());
            let mut name_buf = [0u16; 260];
            for &hmod in mods.iter().take(count) {
                let n = GetModuleBaseNameW(
                    handle,
                    hmod,
                    name_buf.as_mut_ptr(),
                    u32::try_from(name_buf.len()).unwrap_or(260),
                );
                if n > 0 {
                    let mod_name =
                        String::from_utf16_lossy(name_buf.get(..n as usize).unwrap_or_default());
                    if mod_name.eq_ignore_ascii_case(&lib_name) {
                        matched = true;
                        break;
                    }
                }
            }
        }
        let _ = CloseHandle(handle);
        matched
    };
    Ok(Some(Value::from(found)))
}

#[intrinsic_method(
    "sun/tools/attach/AttachProviderImpl.tempPath()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn temp_path<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let mut buf = vec![0u16; 260];
    #[expect(
        unsafe_code,
        reason = "query Windows temporary directory path via GetTempPathW"
    )]
    // SAFETY: `GetTempPathW` writes at most `buf.len()` UTF-16 code units.
    let len = unsafe {
        let n = GetTempPathW(u32::try_from(buf.len()).unwrap_or(260), buf.as_mut_ptr());
        if n as usize > buf.len() {
            buf.resize(n as usize + 1, 0);
            GetTempPathW(
                u32::try_from(buf.len()).unwrap_or(u32::MAX),
                buf.as_mut_ptr(),
            )
        } else {
            n
        }
    };
    if len == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let text = String::from_utf16_lossy(buf.get(..len as usize).unwrap_or_default());
    Ok(Some(text.to_object(&thread).await?))
}

#[intrinsic_method(
    "sun/tools/attach/AttachProviderImpl.volumeFlags(Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn volume_flags<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(vol_obj) = parameters.pop_reference()? else {
        return Ok(Some(Value::Long(0)));
    };
    let vol = vol_obj.as_object_view()?.as_string()?;
    let wide: Vec<u16> = vol.encode_utf16().chain(std::iter::once(0)).collect();
    let mut flags = 0u32;
    #[expect(
        unsafe_code,
        reason = "query Windows volume capability flags via GetVolumeInformationW"
    )]
    // SAFETY: `wide` is NUL-terminated UTF-16 and `flags` is a valid out-pointer.
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut flags,
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        Ok(Some(Value::Long(0)))
    } else {
        Ok(Some(Value::Long(i64::from(flags))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::VM;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_windows_attach_provider_impl() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        let tmp = temp_path(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("temp path")
            .as_string()?;
        assert!(!tmp.is_empty());

        let root = tmp.get(..3).unwrap_or("C:\\").to_object(&thread).await?;
        let flags = volume_flags(Arc::clone(&thread), Parameters::new(vec![root]))?
            .expect("flags")
            .as_i64()?;
        assert!(flags >= 0);

        let arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 512]));
        let count = enum_processes(
            Arc::clone(&thread),
            Parameters::new(vec![arr, Value::Int(512)]),
        )?
        .expect("count")
        .as_i32()?;
        assert!(count > 0);

        let cur_pid = i32::try_from(std::process::id()).unwrap_or(0);
        let lib = "kernel32.dll".to_object(&thread).await?;
        let loaded = is_library_loaded_by_process(
            Arc::clone(&thread),
            Parameters::new(vec![lib, Value::Int(cur_pid)]),
        )?;
        assert_eq!(loaded, Some(Value::from(true)));

        let bogus = "definitely_missing_xyz123.dll".to_object(&thread).await?;
        let missing = is_library_loaded_by_process(
            thread,
            Parameters::new(vec![bogus, Value::Int(cur_pid)]),
        )?;
        assert_eq!(missing, Some(Value::from(false)));
        Ok(())
    }
}
