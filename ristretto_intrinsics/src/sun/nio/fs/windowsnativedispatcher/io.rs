use super::helpers::last_windows_error;
use crate::sun::nio::ch::iocp::{self, CompletionPacket};
use crate::sun::nio::fs::common::throw_windows_exception;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct GuestOverlappedOperation {
    result: Mutex<Option<(i32, u32)>>,
    notification: tokio::sync::Notify,
}

#[derive(Default)]
struct GuestOverlappedOperations(Mutex<HashMap<(i64, i64), Arc<GuestOverlappedOperation>>>);

fn overlapped_operations<V: VM + ?Sized>(vm: &V) -> Result<Arc<GuestOverlappedOperations>> {
    vm.resource_manager()
        .get_or_init(GuestOverlappedOperations::default)
}

fn begin_guest_overlapped<V: VM + ?Sized>(
    vm: &V,
    handle: i64,
    overlapped: i64,
) -> Result<Arc<GuestOverlappedOperation>> {
    let operation = Arc::new(GuestOverlappedOperation::default());
    let operations = overlapped_operations(vm)?;
    let mut operations = operations
        .0
        .lock()
        .map_err(|_| InternalError("poisoned overlapped operation map".to_string()))?;
    if let Some(previous) = operations.get(&(handle, overlapped))
        && previous
            .result
            .lock()
            .map_err(|_| InternalError("poisoned overlapped result".to_string()))?
            .is_none()
    {
        return Err(InternalError(
            "overlapped operation already pending".to_string(),
        ));
    }
    operations.insert((handle, overlapped), operation.clone());
    Ok(operation)
}

fn finish_guest_overlapped(operation: &GuestOverlappedOperation, error: i32, transferred: u32) {
    if let Ok(mut result) = operation.result.lock() {
        *result = Some((error, transferred));
    }
    operation.notification.notify_waiters();
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CancelIo(J)V", Any)]
pub async fn cancel_io<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_file = parameters.pop_long()?;
    let vm = thread.vm()?;
    let file = vm.file_handles().get(&h_file).await;
    let Some(file) = file else {
        return Err(throw_windows_exception(&thread, 6).await);
    };
    use std::os::windows::io::AsRawHandle;
    let raw_handle = file.file.as_raw_handle() as usize;
    drop(file);
    #[expect(unsafe_code)]
    // SAFETY: `raw_handle` is from a managed file and a null `OVERLAPPED` pointer cancels all I/O.
    let ok = unsafe {
        use windows_sys::Win32::Foundation::HANDLE;
        windows_sys::Win32::System::IO::CancelIoEx(raw_handle as HANDLE, std::ptr::null())
    };
    if ok == 0 {
        return Err(throw_windows_exception(&thread, last_windows_error()).await);
    }
    Ok(None)
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CreateEvent(ZZ)J", Any)]
pub async fn create_event<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let initial_state = parameters.pop_bool()?;
    let manual_reset = parameters.pop_bool()?;
    let (handle, error) = {
        #[expect(unsafe_code)]
        // SAFETY: `CreateEventW` accepts null security attributes and a null event name.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                manual_reset.into(),
                initial_state.into(),
                std::ptr::null(),
            )
        };
        let error = if handle.is_null() {
            last_windows_error()
        } else {
            0
        };
        (handle as usize, error)
    };
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(Some(Value::Long(handle as i64)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.CreateIoCompletionPort(JJJ)J", Any)]
pub async fn create_io_completion_port<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let completion_key = parameters.pop_long()?;
    let existing_port = parameters.pop_long()?;
    let file_handle = parameters.pop_long()?;
    let completion_key = i32::try_from(completion_key)
        .map_err(|_| InternalError("completion key is outside the Win32 range".to_string()))?;
    let vm = thread.vm()?;
    if file_handle != -1 && vm.file_handles().get(&file_handle).await.is_none() {
        return Err(throw_windows_exception(&thread, 6).await);
    }
    let port = iocp::create_or_associate(&*vm, file_handle, existing_port, completion_key)?;
    Ok(Some(Value::Long(port)))
}

#[intrinsic_method("sun/nio/fs/WindowsNativeDispatcher.GetOverlappedResult(JJ)I", Any)]
pub async fn get_overlapped_result<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lp_overlapped = parameters.pop_long()?;
    let h_file = parameters.pop_long()?;
    let vm = thread.vm()?;
    let operations = overlapped_operations(&*vm)?;
    let operation = operations
        .0
        .lock()
        .map_err(|_| InternalError("poisoned overlapped operation map".to_string()))?
        .get(&(h_file, lp_overlapped))
        .cloned()
        .ok_or_else(|| InternalError("GetOverlappedResult: unknown operation".to_string()))?;
    let (error, transferred) = loop {
        let notified = operation.notification.notified();
        let completed = *operation
            .result
            .lock()
            .map_err(|_| InternalError("poisoned overlapped result".to_string()))?;
        if let Some(result) = completed {
            break result;
        }
        notified.await;
    };
    operations
        .0
        .lock()
        .map_err(|_| InternalError("poisoned overlapped operation map".to_string()))?
        .remove(&(h_file, lp_overlapped));
    if error != 0 {
        return Err(throw_windows_exception(&thread, error).await);
    }
    Ok(Some(Value::Int(transferred.cast_signed())))
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.GetQueuedCompletionStatus0(JLsun/nio/fs/WindowsNativeDispatcher$CompletionStatus;)V",
    Any
)]
pub async fn get_queued_completion_status0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let status_gc = parameters
        .pop_reference()?
        .ok_or_else(|| InternalError("GetQueuedCompletionStatus0: null status".to_string()))?;
    let completion_port = parameters.pop_long()?;
    let vm = thread.vm()?;
    let completion = iocp::receive(&*vm, completion_port).await?;
    let mut guard = status_gc.as_reference_mut()?;
    let FlatReferenceMut::Object(obj) = &mut guard else {
        return Err(InternalError(
            "GetQueuedCompletionStatus0: not an object".to_string(),
        ));
    };
    obj.set_value("error", Value::Int(completion.error))?;
    obj.set_value("bytesTransferred", Value::Int(completion.bytes_transferred))?;
    obj.set_value(
        "completionKey",
        Value::Long(i64::from(completion.completion_key)),
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.PostQueuedCompletionStatus(JJ)V",
    Any
)]
pub fn post_queued_completion_status<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let completion_key = parameters.pop_long()?;
    let completion_port = parameters.pop_long()?;
    let vm = thread.vm()?;
    iocp::post_to_port(
        &*vm,
        completion_port,
        CompletionPacket {
            error: 0,
            bytes_transferred: 0,
            completion_key: i32::try_from(completion_key).unwrap_or(0),
            overlapped: 0,
        },
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/WindowsNativeDispatcher.ReadDirectoryChangesW(JJIZIJJ)V",
    Any
)]
#[expect(
    clippy::too_many_lines,
    reason = "issuing and completing one overlapped Win32 directory operation is one state machine"
)]
pub async fn read_directory_changes_w<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_overlapped = parameters.pop_long()?;
    let bytes_returned_address = parameters.pop_long()?;
    let filter = parameters.pop_int()?;
    let watch_sub_tree = parameters.pop_bool()?;
    let buffer_length = parameters.pop_int()?;
    let buffer_address = parameters.pop_long()?;
    let h_directory = parameters.pop_long()?;
    let size = usize::try_from(buffer_length)
        .map_err(|_| InternalError("ReadDirectoryChangesW: negative buffer length".to_string()))?;
    let vm = thread.vm()?;
    if vm
        .native_memory()
        .try_read_bytes(buffer_address, size)
        .is_none()
        || vm
            .native_memory()
            .try_read_bytes(bytes_returned_address, 4)
            .is_none()
    {
        return Err(throw_windows_exception(&thread, 998 /* ERROR_NOACCESS */).await);
    }
    let file = vm
        .file_handles()
        .get(&h_directory)
        .await
        .ok_or_else(|| InternalError("ReadDirectoryChangesW: invalid handle".to_string()))?;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    let raw_handle = file.file.as_raw_handle() as usize;
    drop(file);
    let target = iocp::begin_operation(&*vm, h_directory)?;
    let guest_operation = match begin_guest_overlapped(&*vm, h_directory, p_overlapped) {
        Ok(operation) => operation,
        Err(error) => {
            iocp::abandon_operation(&*vm, target)?;
            return Err(error);
        }
    };
    let mut buffer = vec![0u8; size];
    let mut overlapped = Box::<OVERLAPPED>::default();
    let mut initial_bytes = 0u32;
    #[expect(unsafe_code)]
    // SAFETY: `raw_handle` is from a managed directory handle, `buffer` has `size` writable bytes,
    // and `overlapped`/`initial_bytes` are valid out-pointers; `buffer` and `overlapped` stay
    // alive until the blocking task below completes `GetOverlappedResult`.
    let issued = unsafe {
        windows_sys::Win32::Storage::FileSystem::ReadDirectoryChangesW(
            raw_handle as HANDLE,
            buffer.as_mut_ptr().cast(),
            u32::try_from(size).unwrap_or(u32::MAX),
            watch_sub_tree.into(),
            filter.cast_unsigned(),
            &raw mut initial_bytes,
            &raw mut *overlapped,
            None,
        )
    };
    if issued == 0 {
        let error = last_windows_error();
        if error.cast_unsigned() != ERROR_IO_PENDING {
            iocp::abandon_operation(&*vm, target)?;
            overlapped_operations(&*vm)?
                .0
                .lock()
                .map_err(|_| InternalError("poisoned overlapped operation map".to_string()))?
                .remove(&(h_directory, p_overlapped));
            drop(overlapped);
            return Err(throw_windows_exception(&thread, error).await);
        }
    }

    let overlapped_pointer = Box::into_raw(overlapped) as usize;
    tokio::task::spawn_blocking(move || {
        #[expect(unsafe_code)]
        // SAFETY: `overlapped_pointer` came from `Box::into_raw` above and is reclaimed once here.
        let overlapped = unsafe { Box::from_raw(overlapped_pointer as *mut OVERLAPPED) };
        let mut transferred = initial_bytes;
        #[expect(unsafe_code)]
        // SAFETY: `overlapped` and `buffer` are owned by this closure, `transferred` is a valid
        // out-pointer, and `bWait = 1` waits until Win32 finishes using them.
        let ok = unsafe {
            GetOverlappedResult(
                raw_handle as HANDLE,
                &raw const *overlapped,
                &raw mut transferred,
                1,
            )
        };
        let mut error = if ok == 0 { last_windows_error() } else { 0 };
        let mut transferred_usize = usize::try_from(transferred).unwrap_or(0).min(buffer.len());
        if error == 0 {
            let transferred_bytes = buffer.get(..transferred_usize);
            let transferred_value = transferred.to_ne_bytes();
            let wrote_result = transferred_bytes
                .is_some_and(|bytes| vm.native_memory().try_write_bytes(buffer_address, bytes));
            let wrote_length = vm
                .native_memory()
                .try_write_bytes(bytes_returned_address, &transferred_value);
            if !wrote_result || !wrote_length {
                error = 998; // ERROR_NOACCESS
                transferred = 0;
                transferred_usize = 0;
            }
        }
        finish_guest_overlapped(&guest_operation, error, transferred);
        let _ = iocp::post_operation(&*vm, target, error, transferred_usize, p_overlapped);
    });
    Ok(None)
}
