use super::helpers::{last_windows_error, read_native_wide, wide_string, write_native_structure};
use crate::sun::nio::fs::common::throw_windows_exception;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.FindClose(J)V", Any)]
pub async fn find_close<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    #[expect(unsafe_code)]
    // SAFETY: `FindClose` safely rejects invalid search handles with a zero return value.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::FindClose(
            handle as usize as windows_sys::Win32::Foundation::HANDLE,
        )
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FindFirstFile0(JLsun/nio/fs/WindowsNativeDispatcher$FirstFile;)V",
    Any
)]
pub async fn find_first_file_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let first_file_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("FindFirstFile0: null FirstFile".to_string()))?;
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "FindFirstFile0")?;
    let mut data = windows_sys::Win32::Storage::FileSystem::WIN32_FIND_DATAW::default();
    let (handle, error) = {
        #[expect(unsafe_code)]
        // SAFETY: `path` is NUL-terminated UTF-16 and `data` is a writable `WIN32_FIND_DATAW`.
        let handle = unsafe {
            windows_sys::Win32::Storage::FileSystem::FindFirstFileW(path.as_ptr(), &raw mut data)
        };
        let error = if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            last_windows_error()
        } else {
            0
        };
        (handle as usize, error)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let name_value = thread.intern_string(&wide_string(&data.cFileName)).await?;

    let mut guard = first_file_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError("FindFirstFile0: not an object".to_string()));
    };
    obj.set_value("handle", Value::Long(handle as i64))?;
    obj.set_value("name", name_value)?;
    obj.set_value(
        "attributes",
        Value::Int(data.dwFileAttributes.cast_signed()),
    )?;
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.FindFirstFile1(JJ)J", Any)]
pub async fn find_first_file1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data_address = parameters.pop_long()?;
    let path_address = parameters.pop_long()?;
    let path = read_native_wide(&thread, path_address, "FindFirstFile1")?;
    let mut data = windows_sys::Win32::Storage::FileSystem::WIN32_FIND_DATAW::default();
    #[expect(unsafe_code)]
    // SAFETY: `path` is NUL-terminated UTF-16 and `data` is a writable `WIN32_FIND_DATAW`.
    let handle = unsafe {
        windows_sys::Win32::Storage::FileSystem::FindFirstFileW(path.as_ptr(), &raw mut data)
    };
    if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    if let Err(error) =
        write_native_structure(&*thread.vm()?, data_address, &data, "FindFirstFile1")
    {
        #[expect(unsafe_code)]
        // SAFETY: `handle` was returned by `FindFirstFileW` above and has not yet been closed.
        unsafe {
            windows_sys::Win32::Storage::FileSystem::FindClose(handle);
        }
        return Err(error);
    }
    Ok(Some(Value::Long(handle as usize as i64)))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FindFirstStream0(JLsun/nio/fs/WindowsNativeDispatcher$FirstStream;)V",
    Any
)]
pub async fn find_first_stream0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("FindFirstStream0: null FirstStream".to_string()))?;
    let address = parameters.pop_long()?;
    let path = read_native_wide(&thread, address, "FindFirstStream0")?;
    let mut data = windows_sys::Win32::Storage::FileSystem::WIN32_FIND_STREAM_DATA::default();
    let (handle, error) = {
        #[expect(unsafe_code)]
        // SAFETY: `path` is NUL-terminated UTF-16 and `data` is a writable `WIN32_FIND_STREAM_DATA`
        // matching `FindStreamInfoStandard`.
        let handle = unsafe {
            windows_sys::Win32::Storage::FileSystem::FindFirstStreamW(
                path.as_ptr(),
                windows_sys::Win32::Storage::FileSystem::FindStreamInfoStandard,
                (&raw mut data).cast(),
                0,
            )
        };
        let error = if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            last_windows_error()
        } else {
            0
        };
        (handle as usize, error)
    };
    if error != 0 && error != 38
    /* ERROR_HANDLE_EOF */
    {
        return Err(throw_windows_exception(&thread, error).await);
    }
    let name = if error != 0 {
        Value::Object(None)
    } else {
        thread
            .intern_string(&wide_string(&data.cStreamName))
            .await?
    };
    let mut guard = obj_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(object) = &mut guard else {
        return Err(InternalError("FindFirstStream0: not an object".to_string()));
    };
    object.set_value("handle", Value::Long(handle as i64))?;
    object.set_value("name", name)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FindNextFile(JJ)Ljava/lang/String;",
    LessThanOrEqual(JAVA_17)
)]
pub async fn find_next_file<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    find_next_file_impl(&thread, parameters).await
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FindNextFile0(JJ)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn find_next_file0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    find_next_file_impl(&thread, parameters).await
}

async fn find_next_file_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data_address = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let mut data = windows_sys::Win32::Storage::FileSystem::WIN32_FIND_DATAW::default();
    #[expect(unsafe_code)]
    // SAFETY: `data` is a writable `WIN32_FIND_DATAW` and Win32 validates the search handle.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::FindNextFileW(
            handle as usize as windows_sys::Win32::Foundation::HANDLE,
            &raw mut data,
        )
    };
    if ok == 0 {
        let error = last_windows_error();
        if error == 18
        /* ERROR_NO_MORE_FILES */
        {
            return Ok(Some(Value::Object(None)));
        }
        return Err(throw_windows_exception(thread, error).await);
    }
    write_native_structure(&*thread.vm()?, data_address, &data, "FindNextFile")?;
    Ok(Some(
        thread.intern_string(&wide_string(&data.cFileName)).await?,
    ))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FindNextStream(J)Ljava/lang/String;",
    LessThanOrEqual(JAVA_17)
)]
pub async fn find_next_stream<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    find_next_stream_impl(&thread, parameters).await
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.FindNextStream0(J)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn find_next_stream0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    find_next_stream_impl(&thread, parameters).await
}

async fn find_next_stream_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let mut data = windows_sys::Win32::Storage::FileSystem::WIN32_FIND_STREAM_DATA::default();
    #[expect(unsafe_code)]
    // SAFETY: `data` is a writable `WIN32_FIND_STREAM_DATA` and Win32 validates the search handle.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::FindNextStreamW(
            handle as usize as windows_sys::Win32::Foundation::HANDLE,
            (&raw mut data).cast(),
        )
    };
    if ok == 0 {
        let error = last_windows_error();
        if error == 38 /* ERROR_HANDLE_EOF */ || error == 18
        /* ERROR_NO_MORE_FILES */
        {
            return Ok(Some(Value::Object(None)));
        }
        return Err(throw_windows_exception(thread, error).await);
    }
    Ok(Some(
        thread
            .intern_string(&wide_string(&data.cStreamName))
            .await?,
    ))
}
