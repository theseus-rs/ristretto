#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::Any;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_classloader::Value;
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::{FlatReference, FlatReferenceMut, GcObject};
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_macros::intrinsic_method;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_types::Thread;
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use ristretto_types::{Parameters, Result};
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
use std::sync::Arc;

#[cfg(target_os = "windows")]
mod win32 {
    use std::ffi::c_void;

    pub type Handle = *mut c_void;
    pub const INFINITE: u32 = 0xFFFF_FFFF;
    pub const STILL_ACTIVE: u32 = 259;

    #[expect(unsafe_code)]
    unsafe extern "system" {
        pub safe fn WaitForSingleObject(hHandle: Handle, dwMilliseconds: u32) -> u32;

        pub safe fn GetExitCodeProcess(hProcess: Handle, lpExitCode: *mut u32) -> i32;

        pub safe fn TerminateProcess(hProcess: Handle, uExitCode: u32) -> i32;

        pub safe fn CloseHandle(hObject: Handle) -> i32;

        pub safe fn GetProcessId(hProcess: Handle) -> u32;
    }
}

/// Spawn a child process using the JDK `forkAndExec` parameter convention.
///
/// In Java 9+, `ProcessImpl` replaced `UNIXProcess` on Unix platforms. Both share the same
/// parameter layout, so `UNIXProcess.forkAndExec` (≤ Java 8) delegates here as well.
#[cfg(target_family = "unix")]
#[intrinsic_method(
    "java/lang/ProcessImpl.forkAndExec(I[B[B[BI[BI[B[IZ)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn fork_and_exec<T: Thread + 'static>(
    thread: Arc<T>,
    #[cfg_attr(target_family = "wasm", expect(unused_mut))] mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let redirect_error_stream = parameters.pop_bool()?;
        let fds_ref = parameters.pop_reference()?;
        let dir_ref = parameters.pop_reference()?;
        let _envc = parameters.pop_int()?;
        let env_block_ref = parameters.pop_reference()?;
        let arg_count = parameters.pop_int()?;
        let arg_block_ref = parameters.pop_reference()?;
        let file_ref = parameters.pop_reference()?;
        let _helper_method_ref = parameters.pop_reference()?;
        let _mode = parameters.pop_int()?;

        // Extract the program/file name from the byte array
        let program = extract_null_terminated_string(file_ref.as_ref());
        let vm = thread.vm()?;
        crate::sandbox::check_exec(vm.as_ref(), &program)?;

        // Extract arguments from the arg block (arg_count null-terminated entries, preserving empty args)
        let args = extract_arg_block(arg_block_ref.as_ref(), arg_count);

        // Build the command with std::process::Command so child pipes remain blocking;
        // tokio::process::Command marks pipes O_NONBLOCK, which causes tokio::fs::File
        // blocking reads to fail with EAGAIN when the child has not written yet.
        let mut command = std::process::Command::new(&program);

        // Skip the first argument only when caller did not provide arg_count and argv[0] was duplicated.
        if arg_count < 0 && args.first().is_some_and(|arg| *arg == program) {
            command.args(args.iter().skip(1));
        } else {
            command.args(&args);
        }

        // Set environment variables from envBlock (null-separated KEY=VALUE pairs)
        if let Some(env_ref) = &env_block_ref {
            let env_guard = env_ref.as_reference()?;
            if let FlatReference::ByteArray(env_bytes) = env_guard
                && !env_bytes.is_empty()
            {
                command.env_clear();
                let env_strings = split_null_terminated(env_bytes);
                for env_str in env_strings {
                    if let Some((key, value)) = env_str.split_once('=') {
                        command.env(key, value);
                    }
                }
            }
        }

        // Set working directory (dir_ref is a NUL-terminated C string from ProcessImpl.toCString)
        if let Some(dir_r) = &dir_ref {
            let dir_str = extract_null_terminated_string(Some(dir_r));
            if !dir_str.is_empty() {
                command.current_dir(&dir_str);
            }
        }

        // Configure stdio; always pipe all three streams
        command.stdin(std::process::Stdio::piped());
        command.stdout(std::process::Stdio::piped());
        command.stderr(std::process::Stdio::piped());
        let _ = redirect_error_stream;

        // Spawn the process
        let mut child = command
            .spawn()
            .map_err(|e| ristretto_types::JavaError::IoException(e.to_string()))?;

        let child_pid = child.id();

        // Take ownership of child pipes, store fd numbers in the Java fds array,
        // and register them with the VM's file handle system.
        register_child_pipes(&thread, fds_ref.as_ref(), &mut child).await?;

        // We intentionally leak the child handle here (sans pipes). The process will be
        // managed by destroyProcess/waitForProcessExit using the pid.
        #[expect(
            clippy::mem_forget,
            reason = "child process lifecycle is managed via its PID by destroyProcess/waitForProcessExit"
        )]
        std::mem::forget(child);

        let pid = i32::try_from(child_pid)?;
        Ok(Some(Value::Int(pid)))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, parameters);
        Err(ristretto_types::JavaError::UnsupportedOperationException(
            "java.lang.ProcessImpl.forkAndExec(I[B[B[BI[BI[B[IZ)I".to_string(),
        )
        .into())
    }
}

/// Take ownership of child process pipes, store their fd numbers in the Java fds array,
/// and register them with the VM's file handle system so Java I/O can access them.
#[cfg(all(unix, not(target_family = "wasm")))]
async fn register_child_pipes<T: Thread + 'static>(
    thread: &Arc<T>,
    fds_ref: Option<&GcObject>,
    child: &mut std::process::Child,
) -> Result<()> {
    use crate::java::io::filedescriptor::reserve_stdio;
    use std::os::fd::{AsRawFd, OwnedFd};

    use ristretto_types::VM;
    use ristretto_types::handles::FileHandle;

    let vm = thread.vm()?;
    let file_handles = vm.file_handles();

    // Take ownership of the blocking child pipe descriptors directly.
    let mut pipe_data = Vec::new();

    if let Some(stdin) = child.stdin.take() {
        pipe_data.push((0usize, reserve_stdio(OwnedFd::from(stdin))?));
    }
    if let Some(stdout) = child.stdout.take() {
        pipe_data.push((1usize, reserve_stdio(OwnedFd::from(stdout))?));
    }
    if let Some(stderr) = child.stderr.take() {
        pipe_data.push((2usize, reserve_stdio(OwnedFd::from(stderr))?));
    }

    // Store fd numbers in the Java fds array (no await)
    if let Some(fds_r) = fds_ref {
        let mut fds_guard = fds_r.as_reference_mut()?;
        if let FlatReferenceMut::IntArray(fds) = &mut fds_guard {
            for (idx, owned_fd) in &pipe_data {
                if let Some(slot) = fds.get_mut(*idx) {
                    *slot = owned_fd.as_raw_fd();
                }
            }
        }
    }

    // Register with VM file handles (async, lock released)
    for (_idx, owned_fd) in pipe_data {
        let raw_fd = owned_fd.as_raw_fd();
        let std_file = std::fs::File::from(owned_fd);
        let tokio_file = tokio::fs::File::from_std(std_file);
        let file_handle = FileHandle::from((tokio_file, false));
        file_handles.insert(i64::from(raw_fd), file_handle).await?;
    }

    Ok(())
}

/// No-op on non-Unix platforms; stores -1 for all fds.
#[cfg(not(any(unix, target_family = "wasm")))]
#[expect(clippy::unused_async)]
async fn register_child_pipes<T: Thread + 'static>(
    _thread: &Arc<T>,
    fds_ref: Option<&GcObject>,
    _child: &mut std::process::Child,
) -> Result<()> {
    if let Some(fds_r) = fds_ref {
        let mut fds_guard = fds_r.as_reference_mut()?;
        if let FlatReferenceMut::IntArray(fds) = &mut fds_guard {
            if let Some(slot) = fds.first_mut() {
                *slot = -1;
            }
            if let Some(slot) = fds.get_mut(1) {
                *slot = -1;
            }
            if let Some(slot) = fds.get_mut(2) {
                *slot = -1;
            }
        }
    }
    Ok(())
}

/// Extract a null-terminated string from an optional byte array reference.
#[cfg(not(target_family = "wasm"))]
fn extract_null_terminated_string(reference: Option<&GcObject>) -> String {
    let Some(r) = reference else {
        return String::new();
    };
    let Ok(FlatReference::ByteArray(bytes)) = r.as_reference() else {
        return String::new();
    };
    bytes_to_string_null_terminated(bytes)
}

/// Extract `arg_count` null-terminated arguments from an optional byte array reference,
/// preserving empty string arguments (`""`).
#[cfg(not(target_family = "wasm"))]
#[expect(clippy::cast_sign_loss)]
fn extract_arg_block(reference: Option<&GcObject>, arg_count: i32) -> Vec<String> {
    if arg_count < 0 {
        return extract_null_separated_strings(reference);
    }
    let Ok(expected) = usize::try_from(arg_count) else {
        return Vec::new();
    };
    if expected == 0 {
        return Vec::new();
    }
    let Some(r) = reference else {
        return Vec::new();
    };
    let Ok(FlatReference::ByteArray(bytes)) = r.as_reference() else {
        return Vec::new();
    };
    let mut args = Vec::with_capacity(expected);
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0 {
            let u8_bytes: Vec<u8> = bytes
                .get(start..i)
                .unwrap_or_default()
                .iter()
                .map(|&v| v as u8)
                .collect();
            args.push(String::from_utf8_lossy(&u8_bytes).into_owned());
            start = i + 1;
            if args.len() == expected {
                break;
            }
        }
    }
    if args.len() < expected && start < bytes.len() {
        let u8_bytes: Vec<u8> = bytes
            .get(start..)
            .unwrap_or_default()
            .iter()
            .map(|&v| v as u8)
            .collect();
        args.push(String::from_utf8_lossy(&u8_bytes).into_owned());
    }
    args
}

/// Extract null-separated strings from an optional byte array reference.
#[cfg(not(target_family = "wasm"))]
fn extract_null_separated_strings(reference: Option<&GcObject>) -> Vec<String> {
    let Some(r) = reference else {
        return Vec::new();
    };
    let Ok(FlatReference::ByteArray(bytes)) = r.as_reference() else {
        return Vec::new();
    };
    split_null_terminated(bytes)
}

/// Convert a byte array (i8 values) to a string, stopping at the first null byte.
#[cfg(not(target_family = "wasm"))]
#[expect(clippy::cast_sign_loss)]
fn bytes_to_string_null_terminated(bytes: &[i8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let u8_bytes: Vec<u8> = bytes.iter().take(end).map(|&b| b as u8).collect();
    String::from_utf8_lossy(&u8_bytes).into_owned()
}

/// Convert a byte array (i8 values) to a string.
#[cfg(all(test, not(target_family = "wasm")))]
#[expect(clippy::cast_sign_loss)]
fn bytes_to_string(bytes: &[i8]) -> String {
    let u8_bytes: Vec<u8> = bytes.iter().map(|&b| b as u8).collect();
    String::from_utf8_lossy(&u8_bytes).into_owned()
}

/// Split a byte array (i8 values) at null terminators, returning a vector of strings.
#[cfg(not(target_family = "wasm"))]
#[expect(clippy::cast_sign_loss)]
fn split_null_terminated(bytes: &[i8]) -> Vec<String> {
    let mut result = Vec::new();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0 {
            if i > start {
                let u8_bytes: Vec<u8> = bytes
                    .get(start..i)
                    .unwrap_or_default()
                    .iter()
                    .map(|&b| b as u8)
                    .collect();
                result.push(String::from_utf8_lossy(&u8_bytes).into_owned());
            }
            start = i + 1;
        }
    }
    if start < bytes.len() {
        let u8_bytes: Vec<u8> = bytes
            .get(start..)
            .unwrap_or_default()
            .iter()
            .map(|&b| b as u8)
            .collect();
        result.push(String::from_utf8_lossy(&u8_bytes).into_owned());
    }
    result
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method("java/lang/ProcessImpl.init()V", GreaterThanOrEqual(JAVA_11))]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

/// Returns the Windows `STILL_ACTIVE` constant (259).
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.getStillActive()I", Any)]
pub fn get_still_active<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(
        i32::try_from(win32::STILL_ACTIVE).unwrap_or(259),
    )))
}

/// Select a child's standard stream and retain the parent endpoint when the JDK requested a pipe.
#[cfg(target_os = "windows")]
fn child_standard_stream(
    handle: i64,
    input: bool,
) -> std::io::Result<(std::fs::File, Option<std::fs::File>)> {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    if handle == -1 {
        let (read, write) = io::pipe()?;
        let read = File::from(OwnedHandle::from(read));
        let write = File::from(OwnedHandle::from(write));
        return Ok(if input {
            (read, Some(write))
        } else {
            (write, Some(read))
        });
    }
    let owned = match handle {
        0 => io::stdin().as_handle().try_clone_to_owned()?,
        1 => io::stdout().as_handle().try_clone_to_owned()?,
        2 => io::stderr().as_handle().try_clone_to_owned()?,
        _ => {
            let mut duplicate = std::ptr::null_mut();
            #[expect(unsafe_code)]
            // SAFETY: DuplicateHandle validates the source handle and writes a new owned handle.
            let result = unsafe {
                let process = GetCurrentProcess();
                DuplicateHandle(
                    process,
                    handle as HANDLE,
                    process,
                    &raw mut duplicate,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if result == 0 {
                return Err(io::Error::last_os_error());
            }
            #[expect(unsafe_code)]
            // SAFETY: the successful duplication transferred ownership of this handle to the caller.
            unsafe {
                OwnedHandle::from_raw_handle(duplicate)
            }
        }
    };
    Ok((File::from(owned), None))
}

/// Creates a new process on Windows and returns its handle.
#[cfg(target_os = "windows")]
#[intrinsic_method(
    "java/lang/ProcessImpl.create(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[JZ)J",
    Any
)]
pub async fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use ristretto_types::VM;
    use ristretto_types::handles::{FileHandle, FileModeFlags};
    use std::os::windows::io::IntoRawHandle;
    use std::os::windows::process::CommandExt;

    let redirect_error_stream = parameters.pop_bool()?;
    let handles_array = parameters.pop()?;
    let [stdin, stdout, stderr] = <[i64; 3]>::try_from(handles_array.as_long_vec_ref()?.as_ref())
        .map_err(|_| {
        ristretto_types::Error::InternalError(
            "ProcessImpl requires three standard handles".to_string(),
        )
    })?;
    let dir_value = parameters.pop()?;
    let envblock_value = parameters.pop()?;
    let cmdstr = parameters.pop()?.as_string()?;

    // Parse the command line to extract program and arguments
    let (program, raw_args) = parse_windows_command_line(&cmdstr);
    let vm = thread.vm()?;
    crate::sandbox::check_exec(vm.as_ref(), &program)?;

    let mut command = std::process::Command::new(&program);
    if !raw_args.is_empty() {
        command.raw_arg(&raw_args);
    }

    // Set environment if provided
    if let Ok(envblock) = envblock_value.as_string()
        && !envblock.is_empty()
    {
        command.env_clear();
        for pair in envblock.split('\0') {
            if pair.is_empty() {
                continue;
            }
            if let Some((key, value)) = pair.split_once('=') {
                command.env(key, value);
            }
        }
    }

    // Set working directory if provided
    if let Ok(dir) = dir_value.as_string()
        && !dir.is_empty()
    {
        command.current_dir(&dir);
    }

    let vm = thread.vm()?;
    let io_error =
        |error: std::io::Error| ristretto_types::JavaError::IoException(error.to_string());
    let (child_in, parent_in) = child_standard_stream(stdin, true).map_err(io_error)?;
    let (child_out, parent_out) = child_standard_stream(stdout, false).map_err(io_error)?;
    let (child_err, parent_err) = if redirect_error_stream {
        (child_out.try_clone().map_err(io_error)?, None)
    } else {
        child_standard_stream(stderr, false).map_err(io_error)?
    };
    let child = command
        .stdin(child_in)
        .stdout(child_out)
        .stderr(child_err)
        .spawn()
        .map_err(io_error)?;
    let mut result = [-1; 3];
    for (slot, (endpoint, mode)) in result.iter_mut().zip([
        (parent_in, FileModeFlags::empty()),
        (parent_out, FileModeFlags::READ_ONLY),
        (parent_err, FileModeFlags::READ_ONLY),
    ]) {
        if let Some(endpoint) = endpoint {
            let file = tokio::fs::File::from_std(endpoint);
            let fd = crate::java::io::filedescriptor::raw_file_descriptor(&file)?;
            vm.file_handles()
                .insert(fd, FileHandle::from((file, mode)))
                .await?;
            *slot = fd;
        }
    }
    handles_array.as_long_vec_mut()?.copy_from_slice(&result);
    Ok(Some(Value::Long(child.into_raw_handle() as i64)))
}

/// Gets the process ID from a Windows process handle.
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.getProcessId0(J)I", GreaterThanOrEqual(JAVA_11))]
pub fn get_process_id_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let pid = win32::GetProcessId(handle as win32::Handle);
    Ok(Some(Value::Int(i32::try_from(pid)?)))
}

/// Waits for a process to complete (blocking).
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.waitForInterruptibly(J)V", Any)]
pub async fn wait_for_interruptibly<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    tokio::task::spawn_blocking(move || {
        win32::WaitForSingleObject(handle as win32::Handle, win32::INFINITE);
    })
    .await
    .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
    Ok(None)
}

/// Waits for a process to complete with a timeout (blocking).
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.waitForTimeoutInterruptibly(JJ)V", Any)]
pub async fn wait_for_timeout_interruptibly<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let timeout_millis = parameters.pop_long()?;
    let handle = parameters.pop_long()?;
    let timeout = u32::try_from(timeout_millis).unwrap_or(win32::INFINITE);
    tokio::task::spawn_blocking(move || {
        win32::WaitForSingleObject(handle as win32::Handle, timeout);
    })
    .await
    .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
    Ok(None)
}

/// Gets the exit code of a process.
#[cfg(target_os = "windows")]
#[expect(clippy::cast_possible_wrap)]
#[intrinsic_method("java/lang/ProcessImpl.getExitCodeProcess(J)I", Any)]
pub fn get_exit_code_process<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let mut exit_code: u32 = 0;
    win32::GetExitCodeProcess(handle as win32::Handle, &raw mut exit_code);
    Ok(Some(Value::Int(exit_code as i32)))
}

/// Checks if a process is still alive.
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.isProcessAlive(J)Z", Any)]
pub fn is_process_alive<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let mut exit_code: u32 = 0;
    win32::GetExitCodeProcess(handle as win32::Handle, &raw mut exit_code);
    Ok(Some(Value::from(exit_code == win32::STILL_ACTIVE)))
}

/// Terminates a process.
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.terminateProcess(J)V", Any)]
pub fn terminate_process<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    win32::TerminateProcess(handle as win32::Handle, 1);
    Ok(None)
}

/// Closes a Windows handle.
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.closeHandle(J)Z", Any)]
pub fn close_handle<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let result = win32::CloseHandle(handle as win32::Handle);
    Ok(Some(Value::from(result != 0)))
}

/// Opens a file for atomic append and returns a handle.
#[cfg(target_os = "windows")]
#[intrinsic_method("java/lang/ProcessImpl.openForAtomicAppend(Ljava/lang/String;)J", Any)]
pub fn open_for_atomic_append<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use std::fs::OpenOptions;
    use std::os::windows::io::IntoRawHandle;

    let path = parameters.pop()?.as_string()?;
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
    let handle = file.into_raw_handle() as i64;
    Ok(Some(Value::Long(handle)))
}

/// Parse a Windows command line string into the program and remaining arguments.
#[cfg(target_os = "windows")]
fn parse_windows_command_line(cmdstr: &str) -> (String, String) {
    let trimmed = cmdstr.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        // Quoted program name
        if let Some((program, args)) = rest.split_once('"') {
            (program.to_string(), args.trim_start().to_string())
        } else {
            (trimmed.to_string(), String::new())
        }
    } else if let Some((program, args)) = trimmed.split_once(' ') {
        (program.to_string(), args.trim_start().to_string())
    } else {
        (trimmed.to_string(), String::new())
    }
}

/// JDK 8 alias for `ProcessImpl.closeHandle(J)Z`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use close_handle as close_handle_windows_v8;

/// JDK 8 alias for `ProcessImpl.create(...)J`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use create as create_windows_v8;

/// JDK 8 alias for `ProcessImpl.getExitCodeProcess(J)I`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use get_exit_code_process as get_exit_code_process_windows_v8;

/// JDK 8 alias for `ProcessImpl.getStillActive()I`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use get_still_active as get_still_active_windows_v8;

/// JDK 8 alias for `ProcessImpl.isProcessAlive(J)Z`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use is_process_alive as is_process_alive_windows_v8;

/// JDK 8 alias for `ProcessImpl.openForAtomicAppend(Ljava/lang/String;)J`;
/// delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use open_for_atomic_append as open_for_atomic_append_windows_v8;

/// JDK 8 alias for `ProcessImpl.terminateProcess(J)V`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use terminate_process as terminate_process_windows_v8;

/// JDK 8 alias for `ProcessImpl.waitForInterruptibly(J)V`; delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use wait_for_interruptibly as wait_for_interruptibly_windows_v8;

/// JDK 8 alias for `ProcessImpl.waitForTimeoutInterruptibly(JJ)V`;
/// delegates to the modern implementation.
#[cfg(target_os = "windows")]
pub use wait_for_timeout_interruptibly as wait_for_timeout_interruptibly_windows_v8;

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_gc::GarbageCollector;

    /// Returns the platform-appropriate command for echoing text.
    fn echo_command() -> (&'static str, &'static str) {
        if cfg!(target_os = "windows") {
            ("cmd.exe", "cmd.exe")
        } else {
            ("/bin/echo", "/bin/echo")
        }
    }

    /// Returns the echo arg block bytes for a given message, suitable for `forkAndExec`.
    #[expect(clippy::cast_possible_wrap)]
    fn echo_arg_block(msg: &str) -> Vec<i8> {
        if cfg!(target_os = "windows") {
            let s = format!("cmd.exe\0/C\0echo\0{msg}\0");
            s.into_bytes().iter().map(|&b| b as i8).collect()
        } else {
            let s = format!("/bin/echo\0{msg}\0");
            s.into_bytes().iter().map(|&b| b as i8).collect()
        }
    }

    /// Returns the argc for echo commands (program name + args).
    fn echo_argc(extra_args: usize) -> i32 {
        if cfg!(target_os = "windows") {
            i32::try_from(3 + extra_args).unwrap_or(3)
        } else {
            i32::try_from(1 + extra_args).unwrap_or(1)
        }
    }

    /// Returns the platform-appropriate file bytes (program path with null terminator).
    #[expect(clippy::cast_possible_wrap)]
    fn echo_file_bytes() -> Vec<i8> {
        let (path, _) = echo_command();
        let mut s = path.to_string();
        s.push('\0');
        s.into_bytes().iter().map(|&b| b as i8).collect()
    }

    /// Build standard `fork_and_exec` parameters from file bytes, arg bytes, argc,
    /// and optional env/dir/fds references.
    struct ForkParamsBuilder {
        file_bytes: Vec<i8>,
        arg_bytes: Vec<i8>,
        argc: i32,
        env_ref: Option<Value>,
        envc: i32,
        dir_ref: Option<Value>,
        fds_ref: Option<Value>,
        redirect_error_stream: bool,
    }

    impl ForkParamsBuilder {
        fn new(file_bytes: Vec<i8>, arg_bytes: Vec<i8>, argc: i32) -> Self {
            Self {
                file_bytes,
                arg_bytes,
                argc,
                env_ref: None,
                envc: 0,
                dir_ref: None,
                fds_ref: None,
                redirect_error_stream: false,
            }
        }

        fn build(self, gc: &Arc<GarbageCollector>) -> Parameters {
            let file_ref = Value::new_object(gc, Reference::from(self.file_bytes));
            let arg_ref = Value::new_object(gc, Reference::from(self.arg_bytes));
            let env = self.env_ref.unwrap_or(Value::Object(None));
            let dir = self.dir_ref.unwrap_or(Value::Object(None));
            let fds = self
                .fds_ref
                .unwrap_or_else(|| Value::new_object(gc, Reference::from(vec![0i32; 3])));
            let helper_ref = Value::Object(None);

            let mut parameters = Parameters::default();
            parameters.push_int(0); // mode
            parameters.push(helper_ref); // helperMethod
            parameters.push(file_ref); // file
            parameters.push(arg_ref); // argBlock
            parameters.push_int(self.argc); // argc
            parameters.push(env); // envBlock
            parameters.push_int(self.envc); // envc
            parameters.push(dir); // dir
            parameters.push(fds); // fds
            parameters.push_bool(self.redirect_error_stream);
            parameters
        }
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fork_and_exec_empty_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fork_and_exec(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fork_and_exec() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();

        let parameters =
            ForkParamsBuilder::new(echo_file_bytes(), echo_arg_block("hello"), echo_argc(1))
                .build(&gc);

        let result = fork_and_exec(thread, parameters).await?;
        let pid = result.expect("expected pid").as_i32()?;
        assert!(pid > 0);
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fork_and_exec_with_env() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();

        #[expect(clippy::cast_possible_wrap)]
        let env_bytes: Vec<i8> = b"FOO=bar\0BAZ=qux\0".iter().map(|&b| b as i8).collect();
        let env_ref = Value::new_object(&gc, Reference::from(env_bytes));

        let mut builder =
            ForkParamsBuilder::new(echo_file_bytes(), echo_arg_block("test"), echo_argc(1));
        builder.env_ref = Some(env_ref);
        builder.envc = 2;
        let parameters = builder.build(&gc);

        let result = fork_and_exec(thread, parameters).await?;
        let pid = result.expect("expected pid").as_i32()?;
        assert!(pid > 0);
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fork_and_exec_with_dir() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();

        let temp_dir = std::env::temp_dir();
        let dir_str = temp_dir.to_string_lossy();
        #[expect(clippy::cast_possible_wrap)]
        let dir_bytes: Vec<i8> = dir_str.as_bytes().iter().map(|&b| b as i8).collect();
        let dir_ref = Value::new_object(&gc, Reference::from(dir_bytes));

        let mut builder =
            ForkParamsBuilder::new(echo_file_bytes(), echo_arg_block("dir_test"), echo_argc(1));
        builder.dir_ref = Some(dir_ref);
        let parameters = builder.build(&gc);

        let result = fork_and_exec(thread, parameters).await?;
        let pid = result.expect("expected pid").as_i32()?;
        assert!(pid > 0);
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fork_and_exec_redirect_error_stream() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();

        let mut builder =
            ForkParamsBuilder::new(echo_file_bytes(), echo_arg_block("redirect"), echo_argc(1));
        builder.redirect_error_stream = true;
        let parameters = builder.build(&gc);

        let result = fork_and_exec(thread, parameters).await?;
        let pid = result.expect("expected pid").as_i32()?;
        assert!(pid > 0);
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_fork_and_exec_null_fds() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();

        let mut builder =
            ForkParamsBuilder::new(echo_file_bytes(), echo_arg_block("null_fds"), echo_argc(1));
        builder.fds_ref = Some(Value::Object(None));
        let parameters = builder.build(&gc);

        let result = fork_and_exec(thread, parameters).await?;
        let pid = result.expect("expected pid").as_i32()?;
        assert!(pid > 0);
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[test]
    fn test_bytes_to_string_null_terminated() {
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"hello\0world".iter().map(|&b| b as i8).collect();
        assert_eq!(bytes_to_string_null_terminated(&bytes), "hello");
    }

    #[test]
    fn test_bytes_to_string_null_terminated_no_null() {
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"hello".iter().map(|&b| b as i8).collect();
        assert_eq!(bytes_to_string_null_terminated(&bytes), "hello");
    }

    #[test]
    fn test_bytes_to_string_null_terminated_empty() {
        let bytes: Vec<i8> = vec![];
        assert_eq!(bytes_to_string_null_terminated(&bytes), "");
    }

    #[test]
    fn test_bytes_to_string() {
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"hello".iter().map(|&b| b as i8).collect();
        assert_eq!(bytes_to_string(&bytes), "hello");
    }

    #[test]
    fn test_bytes_to_string_empty() {
        let bytes: Vec<i8> = vec![];
        assert_eq!(bytes_to_string(&bytes), "");
    }

    #[test]
    fn test_split_null_terminated() {
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"hello\0world\0".iter().map(|&b| b as i8).collect();
        assert_eq!(split_null_terminated(&bytes), vec!["hello", "world"]);
    }

    #[test]
    fn test_split_null_terminated_no_trailing_null() {
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"hello\0world".iter().map(|&b| b as i8).collect();
        assert_eq!(split_null_terminated(&bytes), vec!["hello", "world"]);
    }

    #[test]
    fn test_split_null_terminated_empty() {
        let bytes: Vec<i8> = vec![];
        let result: Vec<String> = split_null_terminated(&bytes);
        assert_eq!(result, [] as [String; 0]);
    }

    #[test]
    fn test_split_null_terminated_single() {
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"single\0".iter().map(|&b| b as i8).collect();
        assert_eq!(split_null_terminated(&bytes), vec!["single"]);
    }

    #[test]
    fn test_extract_null_terminated_string_none() {
        let result = extract_null_terminated_string(None);
        assert_eq!(result, "");
    }

    #[test]
    fn test_extract_null_terminated_string_some() {
        let gc = GarbageCollector::new();
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"test\0".iter().map(|&b| b as i8).collect();
        let Value::Object(Some(gc_ref)) = Value::new_object(&gc, Reference::from(bytes)) else {
            panic!("expected byte array object");
        };
        let result = extract_null_terminated_string(Some(&gc_ref));
        assert_eq!(result, "test");
    }

    #[test]
    fn test_extract_null_separated_strings_none() {
        let result = extract_null_separated_strings(None);
        assert_eq!(result, [] as [String; 0]);
    }

    #[test]
    fn test_extract_null_separated_strings_some() {
        let gc = GarbageCollector::new();
        #[expect(clippy::cast_possible_wrap)]
        let bytes: Vec<i8> = b"one\0two\0".iter().map(|&b| b as i8).collect();
        let Value::Object(Some(gc_ref)) = Value::new_object(&gc, Reference::from(bytes)) else {
            panic!("expected byte array object");
        };
        let result = extract_null_separated_strings(Some(&gc_ref));
        assert_eq!(result, vec!["one", "two"]);
    }

    #[test]
    fn test_extract_null_terminated_string_non_byte_array() {
        let gc = GarbageCollector::new();
        let Value::Object(Some(gc_ref)) = Value::new_object(&gc, Reference::from(vec![1i32, 2, 3]))
        else {
            panic!("expected int array object");
        };
        let result = extract_null_terminated_string(Some(&gc_ref));
        assert_eq!(result, "");
    }

    #[test]
    fn test_extract_null_separated_strings_non_byte_array() {
        let gc = GarbageCollector::new();
        let Value::Object(Some(gc_ref)) = Value::new_object(&gc, Reference::from(vec![1i32, 2, 3]))
        else {
            panic!("expected int array object");
        };
        let result = extract_null_separated_strings(Some(&gc_ref));
        assert_eq!(result, [] as [String; 0]);
    }

    #[cfg(target_os = "windows")]
    async fn make_string<T: Thread + 'static>(thread: &Arc<T>, s: &str) -> Result<Value> {
        use ristretto_types::JavaObject;
        s.to_string().to_object(thread.as_ref()).await
    }

    #[cfg(target_os = "windows")]
    async fn spawn_test_process<T: Thread + 'static>(
        thread: &Arc<T>,
        gc: &Arc<GarbageCollector>,
    ) -> Result<i64> {
        let cmd = make_string(thread, "cmd.exe /C exit 0").await?;
        let env = Value::Object(None);
        let dir = Value::Object(None);
        let std_handles = Value::new_object(gc, Reference::from(vec![0i64, 1, 2]));
        let mut params = Parameters::default();
        params.push(cmd);
        params.push(env);
        params.push(dir);
        params.push(std_handles);
        params.push_bool(false);
        let result = create(thread.clone(), params).await?.expect("handle");
        Ok(result.as_i64()?)
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn child_process_writes_separate_and_merged_output_pipes() -> Result<()> {
        use ristretto_types::VM;
        use tokio::io::AsyncReadExt;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        for merge in [false, true] {
            let handles = Value::new_object(gc, Reference::from(vec![-1i64; 3]));
            let command =
                make_string(&thread, r#"cmd.exe /d /c "echo first& echo second 1>&2""#).await?;
            let process = create(
                thread.clone(),
                Parameters::new(vec![
                    command,
                    Value::Object(None),
                    Value::Object(None),
                    handles.clone(),
                    Value::from(merge),
                ]),
            )
            .await?
            .expect("process handle");
            wait_for_interruptibly(thread.clone(), Parameters::new(vec![process.clone()])).await?;
            let [stdin, stdout, stderr] = <[i64; 3]>::try_from(handles.as_long_vec_ref()?.as_ref())
                .expect("three descriptors");
            vm.file_handles()
                .remove(&stdin)
                .await
                .expect("standard input");
            let read = async |fd| -> Result<String> {
                let mut file = vm.file_handles().remove(&fd).await.expect("stream").file;
                let mut data = String::new();
                file.read_to_string(&mut data).await?;
                Ok(data)
            };
            let output = read(stdout).await?;
            if merge {
                assert_eq!(stderr, -1);
                assert_eq!(
                    output.lines().map(str::trim).collect::<Vec<_>>(),
                    ["first", "second"]
                );
            } else {
                assert_eq!(output.trim(), "first");
                assert_eq!(read(stderr).await?.trim(), "second");
            }
            assert!(
                close_handle(thread.clone(), Parameters::new(vec![process]))?
                    .expect("closed process")
                    .as_bool()?
            );
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_still_active() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = get_still_active(thread, Parameters::default())?.expect("value");
        assert_eq!(value.as_i32()?, 259);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_create_and_lifecycle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();
        let handle = spawn_test_process(&thread, &gc).await?;
        assert_ne!(handle, 0);

        // get_process_id_0
        let pid = get_process_id_0(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
            .expect("pid")
            .as_i32()?;
        assert!(pid > 0);

        // wait_for_interruptibly (process should already be exiting quickly)
        let _ = wait_for_interruptibly(thread.clone(), Parameters::new(vec![Value::Long(handle)]))
            .await?;

        // get_exit_code_process should be 0 after `cmd /C exit 0`
        let exit =
            get_exit_code_process(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
                .expect("exit")
                .as_i32()?;
        assert_eq!(exit, 0);

        // is_process_alive should be false after exit
        let alive = is_process_alive(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
            .expect("alive");
        assert!(!alive.as_bool()?);

        // close_handle should succeed
        let closed = close_handle(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
            .expect("closed");
        assert!(closed.as_bool()?);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wait_for_timeout_interruptibly_with_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // INVALID handle returns immediately with WAIT_FAILED.
        let result = wait_for_timeout_interruptibly(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_terminate_process_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // TerminateProcess(NULL, 1) returns 0; the function still returns Ok(None).
        let result = terminate_process(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close_handle_invalid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = close_handle(thread, Parameters::new(vec![Value::Long(0)]))?.expect("value");
        assert!(!result.as_bool()?);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_exit_code_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            get_exit_code_process(thread, Parameters::new(vec![Value::Long(0)]))?.expect("value");
        // Invalid handle leaves exit_code 0 (function does not error).
        assert_eq!(result.as_i32()?, 0);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_is_process_alive_invalid_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            is_process_alive(thread, Parameters::new(vec![Value::Long(0)]))?.expect("value");
        assert!(!result.as_bool()?);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_open_for_atomic_append() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let temp = std::env::temp_dir().join("ristretto_open_for_atomic_append_test.txt");
        let path_str = temp.to_string_lossy().to_string();
        let path_value = make_string(&thread, &path_str).await?;
        let result =
            open_for_atomic_append(thread, Parameters::new(vec![path_value]))?.expect("handle");
        let handle = result.as_i64()?;
        assert_ne!(handle, 0);
        // Cleanup: convert back to a File and drop it; also remove the temp file.
        #[expect(unsafe_code)]
        // SAFETY: `handle` is a valid owned Windows file handle returned by `open_for_atomic_append`.
        unsafe {
            use std::os::windows::io::FromRawHandle;
            let _ = std::fs::File::from_raw_handle(handle as *mut std::ffi::c_void);
        }
        let _ = std::fs::remove_file(&temp);
        Ok(())
    }

    #[test]
    fn test_parse_windows_command_line_quoted() {
        #[cfg(target_os = "windows")]
        {
            let (program, args) = parse_windows_command_line("\"C:\\path\\program.exe\" arg1 arg2");
            assert_eq!(program, "C:\\path\\program.exe");
            assert_eq!(args, "arg1 arg2");
        }
    }

    #[test]
    fn test_parse_windows_command_line_unquoted() {
        #[cfg(target_os = "windows")]
        {
            let (program, args) = parse_windows_command_line("cmd.exe /C echo hello");
            assert_eq!(program, "cmd.exe");
            assert_eq!(args, "/C echo hello");
        }
    }

    #[test]
    fn test_parse_windows_command_line_program_only() {
        #[cfg(target_os = "windows")]
        {
            let (program, args) = parse_windows_command_line("cmd.exe");
            assert_eq!(program, "cmd.exe");
            assert_eq!(args, "");
        }
    }

    #[test]
    fn test_parse_windows_command_line_unterminated_quote() {
        #[cfg(target_os = "windows")]
        {
            let (program, args) = parse_windows_command_line("\"unterminated");
            assert_eq!(program, "\"unterminated");
            assert_eq!(args, "");
        }
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close_handle_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            close_handle_windows_v8(thread, Parameters::new(vec![Value::Long(0)]))?.expect("value");
        assert!(!result.as_bool()?);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_create_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let gc = GarbageCollector::new();
        let cmd = make_string(&thread, "cmd.exe /C exit 0").await?;
        let std_handles = Value::new_object(&gc, Reference::from(vec![0i64, 1, 2]));
        let mut params = Parameters::default();
        params.push(cmd);
        params.push(Value::Object(None));
        params.push(Value::Object(None));
        params.push(std_handles);
        params.push_bool(false);
        let handle = create_windows_v8(thread.clone(), params)
            .await?
            .expect("handle")
            .as_i64()?;
        assert_ne!(handle, 0);
        // Cleanup
        let _ = wait_for_interruptibly(thread.clone(), Parameters::new(vec![Value::Long(handle)]))
            .await?;
        let _ = close_handle(thread, Parameters::new(vec![Value::Long(handle)]))?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_exit_code_process_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            get_exit_code_process_windows_v8(thread, Parameters::new(vec![Value::Long(0)]))?
                .expect("value");
        assert_eq!(result.as_i32()?, 0);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_still_active_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_still_active_windows_v8(thread, Parameters::default())?.expect("value");
        assert_eq!(result.as_i32()?, 259);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_is_process_alive_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = is_process_alive_windows_v8(thread, Parameters::new(vec![Value::Long(0)]))?
            .expect("value");
        assert!(!result.as_bool()?);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_open_for_atomic_append_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let temp = std::env::temp_dir().join("ristretto_open_for_atomic_append_v8_test.txt");
        let path_str = temp.to_string_lossy().to_string();
        let path_value = make_string(&thread, &path_str).await?;
        let result = open_for_atomic_append_windows_v8(thread, Parameters::new(vec![path_value]))?
            .expect("handle");
        let handle = result.as_i64()?;
        assert_ne!(handle, 0);
        #[expect(unsafe_code)]
        // SAFETY: `handle` is a valid owned Windows file handle returned by `open_for_atomic_append_windows_v8`.
        unsafe {
            use std::os::windows::io::FromRawHandle;
            let _ = std::fs::File::from_raw_handle(handle as *mut std::ffi::c_void);
        }
        let _ = std::fs::remove_file(&temp);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_terminate_process_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = terminate_process_windows_v8(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wait_for_interruptibly_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        // INVALID handle (0) returns WAIT_FAILED immediately on Windows.
        let result =
            wait_for_interruptibly_windows_v8(thread, Parameters::new(vec![Value::Long(0)]))
                .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wait_for_timeout_interruptibly_windows_v8() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = wait_for_timeout_interruptibly_windows_v8(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_extract_arg_block_and_bytes_to_string_edge_cases() {
        let gc = GarbageCollector::new();
        assert_eq!(extract_arg_block(None, 0), [] as [String; 0]);
        assert_eq!(extract_arg_block(None, 2), [] as [String; 0]);
        assert_eq!(extract_arg_block(None, -1), [] as [String; 0]);

        let Value::Object(Some(int_ref)) = Value::new_object(&gc, Reference::from(vec![1i32]))
        else {
            return;
        };
        assert_eq!(extract_arg_block(Some(&int_ref), 1), [] as [String; 0]);

        let raw: Vec<i8> = b"a\0\0tail".iter().copied().map(u8::cast_signed).collect();
        let Value::Object(Some(byte_ref)) = Value::new_object(&gc, Reference::from(raw.clone()))
        else {
            return;
        };
        assert_eq!(extract_arg_block(Some(&byte_ref), 3), vec!["a", "", "tail"]);
        assert_eq!(extract_arg_block(Some(&byte_ref), -1), vec!["a", "tail"]);
        assert_eq!(bytes_to_string(&raw), "a\0\0tail");
    }

    #[cfg(all(unix, not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_fork_and_exec_env_dir_neg_argc_and_missing_binary() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let to_bytes = |s: &[u8]| -> Value {
            let v: Vec<i8> = s.iter().copied().map(u8::cast_signed).collect();
            Value::new_object(gc, Reference::from(v))
        };

        let fds = Value::new_object(gc, Reference::from(vec![-1i32; 3]));
        let params = Parameters::new(vec![
            Value::Int(0),
            Value::Object(None),
            to_bytes(b"/bin/echo\0"),
            to_bytes(b"/bin/echo\0hi\0"),
            Value::Int(-1),
            to_bytes(b"FOO=bar\0NOEQUALS\0"),
            Value::Int(2),
            to_bytes(b"/tmp\0"),
            fds,
            Value::from(true),
        ]);
        let pid = fork_and_exec(thread.clone(), params)
            .await?
            .expect("pid")
            .as_i32()?;
        assert!(pid > 0);
        let _ = super::super::processhandleimpl::wait_for_child(i64::from(pid), true).await?;

        // Nonexistent binary returns IoException
        let bad_params = Parameters::new(vec![
            Value::Int(0),
            Value::Object(None),
            to_bytes(b"/nonexistent/ristretto_missing_bin\0"),
            Value::Object(None),
            Value::Int(0),
            Value::Object(None),
            Value::Int(0),
            Value::Object(None),
            Value::Object(None),
            Value::from(false),
        ]);
        assert!(fork_and_exec(thread, bad_params).await.is_err());
        Ok(())
    }
}
