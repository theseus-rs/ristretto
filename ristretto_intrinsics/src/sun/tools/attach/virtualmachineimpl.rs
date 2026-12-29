#[cfg(target_family = "unix")]
use crate::sun::tools::attach::listener::AttachSocket;
#[cfg(not(target_family = "wasm"))]
use crate::sun::tools::attach::listener::AttachState;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::sun::tools::attach::listener::ensure_unix_listener;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "macos")]
use ristretto_classfile::JAVA_17;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_21;
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_25;
#[cfg(target_os = "windows")]
use ristretto_classfile::VersionSpecification::Between;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_classfile::VersionSpecification::Equal;
#[cfg(not(target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(not(target_family = "wasm"))]
use ristretto_classloader::Value;
#[cfg(not(target_family = "wasm"))]
use ristretto_macros::intrinsic_method;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_types::Error;
#[cfg(target_family = "unix")]
use ristretto_types::JavaError::FileNotFoundException;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaError::{IndexOutOfBoundsException, IoException, NullPointerException};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_types::JavaObject;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::Thread;
#[cfg(target_os = "windows")]
use ristretto_types::VM;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::{Parameters, Result};
#[cfg(not(target_family = "wasm"))]
use std::sync::Arc;

#[cfg(target_os = "macos")]
fn darwin_temp_dir() -> String {
    let mut buf = [0 as libc::c_char; 1024];
    #[expect(
        unsafe_code,
        reason = "query macOS _CS_DARWIN_USER_TEMP_DIR via confstr"
    )]
    // SAFETY: `confstr` writes at most `buf.len()` bytes (NUL-terminated) into `buf`.
    let len = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr(), buf.len()) };
    if len == 0 || len > buf.len() {
        return "/tmp".to_string();
    }
    #[expect(unsafe_code, reason = "read NUL-terminated path returned by confstr")]
    // SAFETY: `confstr` returned `1..=buf.len()`, guaranteeing a NUL terminator inside `buf`.
    let cstr = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    let path = cstr.to_string_lossy().into_owned();
    if path.is_empty() {
        "/tmp".to_string()
    } else {
        path
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
async fn throw_attach_exception<T: Thread + 'static>(
    thread: &Arc<T>,
    class_name: &str,
    message: &str,
) -> Error {
    let Ok(msg_val) = message.to_object(thread).await else {
        return IoException(message.to_string()).into();
    };
    match thread
        .object(class_name, "Ljava/lang/String;", &[msg_val])
        .await
    {
        Ok(throwable) => Error::Throwable(throwable),
        Err(_) => IoException(message.to_string()).into(),
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.checkPermissions(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn check_permissions<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let Some(path_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("path is null".to_string())).into());
    };
    let path = path_obj.as_object_view()?.as_string()?;
    let meta =
        std::fs::symlink_metadata(&path).map_err(|e| IoException(format!("stat {path}: {e}")))?;
    if !meta.file_type().is_socket() {
        return Err(IoException(format!(
            "well-known file {path} is not secure: file is expected to be a socket: S_ISSOCK(sb.st_mode): 0"
        ))
        .into());
    }
    #[expect(
        unsafe_code,
        reason = "query effective UID/GID for attach socket security check"
    )]
    // SAFETY: `geteuid` and `getegid` are thread-safe POSIX queries with no preconditions.
    let (user_id, group_id) = unsafe { (libc::geteuid(), libc::getegid()) };
    if user_id != 0 && meta.uid() != user_id {
        return Err(IoException(format!(
            "well-known file {path} is not secure: file should be owned by the current user (which is {user_id}) but is owned by {}",
            meta.uid()
        ))
        .into());
    }
    if user_id != 0 && meta.gid() != group_id {
        return Err(IoException(format!(
            "well-known file {path} is not secure: file's group should be the current group (which is {group_id}) but the group is {}",
            meta.gid()
        ))
        .into());
    }
    let mode = meta.mode();
    if (mode & 0o066) != 0 {
        return Err(IoException(format!(
            "well-known file {path} is not secure: file should only be readable and writable by the owner but has 0{:03o} access",
            mode & 0o777
        ))
        .into());
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.close(I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn close<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use tokio::io::AsyncWriteExt;

    let fd = parameters.pop_int()?;
    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    let removed = state.sockets.write().remove(&fd);
    if let Some(AttachSocket::Connected(stream)) = removed {
        let _ = stream.lock().await.shutdown().await;
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.connect(ILjava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn connect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(path_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("path is null".to_string())).into());
    };
    let fd = parameters.pop_int()?;
    let path = path_obj.as_object_view()?.as_string()?;
    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    if !state.sockets.read().contains_key(&fd) {
        return Err(IoException("Bad file descriptor".to_string()).into());
    }
    let stream = match tokio::net::UnixStream::connect(&path).await {
        Ok(stream) => stream,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(FileNotFoundException(path).into());
        }
        Err(err) => return Err(IoException(format!("connect {path}: {err}")).into()),
    };
    state.sockets.write().insert(
        fd,
        AttachSocket::Connected(Arc::new(tokio::sync::Mutex::new(stream))),
    );
    Ok(None)
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.createAttachFile0(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn create_attach_file_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use std::os::unix::fs::OpenOptionsExt;

    let Some(path_obj) = parameters.pop_reference()? else {
        return Err(IoException("Must specify a path".to_string()).into());
    };
    let path = path_obj.as_object_view()?.as_string()?;
    let _file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| IoException(format!("open {path}: {e}")))?;
    #[expect(
        unsafe_code,
        reason = "chown newly created attach file to current euid/egid"
    )]
    // SAFETY: `geteuid` and `getegid` are thread-safe POSIX queries.
    let (user_id, group_id) = unsafe { (libc::geteuid(), libc::getegid()) };
    let _ = std::os::unix::fs::chown(&path, Some(user_id), Some(group_id));
    Ok(None)
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.getTempDir()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_temp_dir<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let dir = darwin_temp_dir();
    Ok(Some(dir.to_object(&thread).await?))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.read(I[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn read<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use tokio::io::AsyncReadExt;

    let buf_len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let Some(buf_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("buffer is null".to_string())).into());
    };
    let fd = parameters.pop_int()?;

    let array_len = buf_obj.as_bytes()?.len();
    let (Ok(off_u), Ok(len_u)) = (usize::try_from(off), usize::try_from(buf_len)) else {
        return Err(IndexOutOfBoundsException {
            index: off,
            size: i32::try_from(array_len).unwrap_or(i32::MAX),
        }
        .into());
    };
    if off_u.checked_add(len_u).is_none_or(|end| end > array_len) {
        return Err(IndexOutOfBoundsException {
            index: off,
            size: i32::try_from(array_len).unwrap_or(i32::MAX),
        }
        .into());
    }
    if len_u == 0 {
        return Ok(Some(Value::Int(0)));
    }

    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    let stream = match state.sockets.read().get(&fd) {
        Some(AttachSocket::Connected(s)) => Arc::clone(s),
        _ => return Err(IoException("Bad file descriptor".to_string()).into()),
    };

    let mut tmp = vec![0u8; len_u.min(4096)];
    let n = stream
        .lock()
        .await
        .read(&mut tmp)
        .await
        .map_err(|e| IoException(format!("read: {e}")))?;
    if n == 0 {
        return Ok(Some(Value::Int(-1)));
    }
    let mut dst = buf_obj.as_bytes_mut()?;
    if let Some(target_slice) = dst.get_mut(off_u..off_u + n) {
        for (slot, &b) in target_slice.iter_mut().zip(tmp.iter().take(n)) {
            *slot = b;
        }
    }
    Ok(Some(Value::Int(i32::try_from(n).unwrap_or(i32::MAX))))
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.sendQuitTo(I)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn send_quit_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pid = parameters.pop_int()?;
    if pid > 0 && pid.cast_unsigned() == std::process::id() {
        ensure_unix_listener(&thread, "/tmp").await?;
        return Ok(None);
    }
    #[expect(
        unsafe_code,
        reason = "send SIGQUIT to external JVM process via kill(2)"
    )]
    // SAFETY: `libc::kill` sends `SIGQUIT` to the requested target PID.
    let rc = unsafe { libc::kill(pid, libc::SIGQUIT) };
    if rc != 0 {
        return Err(IoException(format!("kill: {}", std::io::Error::last_os_error())).into());
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
#[intrinsic_method("sun/tools/attach/VirtualMachineImpl.sendQuitTo(I)V", Equal(JAVA_11))]
pub async fn send_quit_to_macos<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pid = parameters.pop_int()?;
    if pid > 0 && pid.cast_unsigned() == std::process::id() {
        ensure_unix_listener(&thread, &darwin_temp_dir()).await?;
        return Ok(None);
    }
    #[expect(
        unsafe_code,
        reason = "send SIGQUIT to external JVM process via kill(2)"
    )]
    // SAFETY: `libc::kill` sends `SIGQUIT` to the requested target PID.
    let rc = unsafe { libc::kill(pid, libc::SIGQUIT) };
    if rc != 0 {
        return Err(IoException(format!("kill: {}", std::io::Error::last_os_error())).into());
    }
    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.socket()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn socket<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Int(state.allocate_socket())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.write(I[BII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn write<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use tokio::io::AsyncWriteExt;

    let buf_len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let Some(buf_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("buffer is null".to_string())).into());
    };
    let fd = parameters.pop_int()?;

    let payload = {
        let bytes = buf_obj.as_bytes()?;
        let (Ok(off_u), Ok(len_u)) = (usize::try_from(off), usize::try_from(buf_len)) else {
            return Err(IndexOutOfBoundsException {
                index: off,
                size: i32::try_from(bytes.len()).unwrap_or(i32::MAX),
            }
            .into());
        };
        let Some(slice) = off_u
            .checked_add(len_u)
            .and_then(|end| bytes.get(off_u..end))
        else {
            return Err(IndexOutOfBoundsException {
                index: off,
                size: i32::try_from(bytes.len()).unwrap_or(i32::MAX),
            }
            .into());
        };
        slice.to_vec()
    };

    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    let stream = match state.sockets.read().get(&fd) {
        Some(AttachSocket::Connected(s)) => Arc::clone(s),
        _ => return Err(IoException("Bad file descriptor".to_string()).into()),
    };
    stream
        .lock()
        .await
        .write_all(&payload)
        .await
        .map_err(|e| IoException(format!("write: {e}")))?;
    Ok(None)
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.checkCatchesAndSendQuitTo(IZ)Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn check_catches_and_send_quit_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throw_if_not_ready = parameters.pop_bool()?;
    let pid = parameters.pop_int()?;

    if pid > 0 && pid.cast_unsigned() == std::process::id() {
        ensure_unix_listener(&thread, &darwin_temp_dir()).await?;
        return Ok(Some(Value::from(true)));
    }
    if pid <= 0 {
        return Err(IoException("No such process".to_string()).into());
    }

    // macOS LP64 `struct kinfo_proc` layout (verified against `<sys/sysctl.h>`):
    // total size = 648 bytes, `kp_proc.p_sigignore` at offset 232 (u32),
    // `kp_proc.p_sigcatch` at offset 236 (u32).
    let kinfo_proc_size = 648usize;
    let sigignore_offset = 232usize;
    let sigcatch_offset = 236usize;

    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut raw = [0u8; 648];
    let mut size = kinfo_proc_size;
    #[expect(
        unsafe_code,
        reason = "query macOS process signal mask via sysctl(KERN_PROC_PID)"
    )]
    // SAFETY: `raw` is a 648-byte writable buffer sized for Darwin's `struct kinfo_proc`.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            4,
            raw.as_mut_ptr().cast::<libc::c_void>(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(IoException(format!("sysctl: {}", std::io::Error::last_os_error())).into());
    }
    if size < sigcatch_offset + 4 {
        return Err(IoException(format!("No such process: {pid}")).into());
    }

    let sigignore = raw
        .get(sigignore_offset..sigignore_offset + 4)
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map_or(0, u32::from_ne_bytes);
    let sigcatch = raw
        .get(sigcatch_offset..sigcatch_offset + 4)
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map_or(0, u32::from_ne_bytes);
    let sigmask = 1u32 << (libc::SIGQUIT - 1);
    let catches = (sigcatch & sigmask) != 0 && (sigignore & sigmask) == 0;
    if catches {
        #[expect(
            unsafe_code,
            reason = "send SIGQUIT to external JVM process via kill(2)"
        )]
        // SAFETY: `libc::kill` delivers `SIGQUIT` to the target PID.
        let kill_rc = unsafe { libc::kill(pid, libc::SIGQUIT) };
        if kill_rc != 0 {
            return Err(IoException(format!("kill: {}", std::io::Error::last_os_error())).into());
        }
        Ok(Some(Value::from(true)))
    } else if throw_if_not_ready {
        Err(throw_attach_exception(
            &thread,
            "com/sun/tools/attach/AttachNotSupportedException",
            &format!("pid: {pid}, state is not ready to participate in attach handshake!"),
        )
        .await)
    } else {
        Ok(Some(Value::from(false)))
    }
}

#[cfg(target_os = "windows")]
fn handle_to_i64(handle: windows_sys::Win32::Foundation::HANDLE) -> i64 {
    u64::try_from(handle as usize).unwrap_or(0).cast_signed()
}

#[cfg(target_os = "windows")]
fn i64_to_handle_usize(raw: i64) -> usize {
    usize::try_from(raw.cast_unsigned()).unwrap_or(0)
}

#[cfg(target_os = "windows")]
fn win_create_pipe_impl(
    ver: i32,
    pipename_ref: Option<&ristretto_classloader::GcObject>,
) -> Result<Option<Value>> {
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND,
    };
    use windows_sys::Win32::System::Pipes::{
        CreateNamedPipeW, NMPWAIT_USE_DEFAULT_WAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    let Some(name_obj) = pipename_ref else {
        return Err(NullPointerException(Some("pipe name is null".to_string())).into());
    };
    let name = name_obj.as_object_view()?.as_string()?;
    if name.len() >= 256 {
        return Err(IoException("pipe name is too long".to_string()).into());
    }
    let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let sddl: Vec<u16> = "D:(A;OICI;GRGW;;;WD)(A;OICI;GA;;;SY)(A;OICI;GA;;;BA)"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let open_mode = if ver == 1 {
        PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
    };

    #[expect(unsafe_code, reason = "create Windows named pipe for Attach API")]
    // SAFETY: `wide_name` and `sddl` are valid NUL-terminated UTF-16 buffers; `sd` is freed
    // immediately after `CreateNamedPipeW` via `LocalFree`.
    let handle = unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let has_sd = ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut sd,
            std::ptr::null_mut(),
        ) != 0;
        let sa = SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let lp_sa = if has_sd {
            &raw const sa
        } else {
            std::ptr::null()
        };
        let h = CreateNamedPipeW(
            wide_name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            128,
            8192,
            NMPWAIT_USE_DEFAULT_WAIT,
            lp_sa,
        );
        if has_sd && !sd.is_null() {
            let _ = LocalFree(sd);
        }
        h
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(IoException("CreateNamedPipe failed".to_string()).into());
    }
    Ok(Some(Value::Long(handle_to_i64(handle))))
}

#[cfg(target_os = "windows")]
async fn win_enqueue_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    h_process: i64,
    ver: i32,
    cmd_ref: Option<&ristretto_classloader::GcObject>,
    pipename_ref: Option<&ristretto_classloader::GcObject>,
    args_ref: Option<&ristretto_classloader::GcObject>,
) -> Result<Option<Value>> {
    use crate::sun::tools::attach::listener::spawn_windows_self_attach;
    use ristretto_classloader::FlatReference;

    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    let entry = state.processes.read().get(&h_process).copied();

    let cmd = match cmd_ref {
        Some(obj) => Some(obj.as_object_view()?.as_string()?),
        None => None,
    };
    let pipename = match pipename_ref {
        Some(obj) => Some(obj.as_object_view()?.as_string()?),
        None => None,
    };
    let mut str_args = Vec::new();
    if let Some(arr_obj) = args_ref {
        let elems = {
            let guard = arr_obj.as_reference()?;
            match &guard {
                FlatReference::Array(arr) => arr.to_vec(),
                _ => Vec::new(),
            }
        };
        for elem in elems {
            if let Ok(obj) = elem.as_object_ref() {
                str_args.push(obj.as_string().unwrap_or_default());
            } else {
                str_args.push(String::new());
            }
        }
    }

    if let Some(proc_entry) = entry
        && proc_entry.is_self
    {
        if cmd.is_none() && pipename.is_none() {
            return Ok(None);
        }
        if let Some(pipe) = pipename {
            spawn_windows_self_attach(&vm, ver, cmd, pipe, str_args);
        }
        return Ok(None);
    }

    Err(throw_attach_exception(
        thread,
        "com/sun/tools/attach/AttachOperationFailedException",
        "External Windows process attach injection is not supported",
    )
    .await)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.closePipe(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn close_pipe<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_pipe = parameters.pop_long()?;
    if h_pipe != 0 && h_pipe != -1 {
        #[expect(unsafe_code, reason = "close Windows named pipe handle")]
        // SAFETY: closing a valid Windows pipe handle owned by `VirtualMachineImpl`.
        unsafe {
            let _ = windows_sys::Win32::Foundation::CloseHandle(
                i64_to_handle_usize(h_pipe) as windows_sys::Win32::Foundation::HANDLE
            );
        }
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.closeProcess(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn close_process<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_process = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    state.processes.write().remove(&h_process);
    if h_process != 0 && h_process != -1 {
        #[expect(unsafe_code, reason = "close Windows process handle")]
        // SAFETY: closing a Windows process handle opened by `openProcess`.
        unsafe {
            let _ = windows_sys::Win32::Foundation::CloseHandle(
                i64_to_handle_usize(h_process) as windows_sys::Win32::Foundation::HANDLE
            );
        }
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.connectPipe(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn connect_pipe<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, HANDLE};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;

    let h_pipe = parameters.pop_long()?;
    let handle_raw = i64_to_handle_usize(h_pipe);
    let res = tokio::task::spawn_blocking(move || {
        #[expect(unsafe_code, reason = "wait for Windows named pipe client connection")]
        // SAFETY: `ConnectNamedPipe` blocks on a valid pipe handle created by `createPipe`.
        let ok = unsafe { ConnectNamedPipe(handle_raw as HANDLE, std::ptr::null_mut()) };
        if ok != 0 {
            return Ok(());
        }
        #[expect(
            unsafe_code,
            reason = "query Win32 GetLastError after ConnectNamedPipe"
        )]
        // SAFETY: `GetLastError` reads thread-local Win32 error code immediately after failure.
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_CONNECTED {
            Ok(())
        } else {
            Err(err)
        }
    })
    .await
    .map_err(|e| IoException(format!("ConnectNamedPipe join: {e}")))?;

    if let Err(err) = res {
        return Err(IoException(format!("ConnectNamedPipe failed (error={err})")).into());
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.createPipe(ILjava/lang/String;)J",
    Equal(JAVA_25)
)]
pub fn create_pipe<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pipename = parameters.pop_reference()?;
    let ver = parameters.pop_int()?;
    win_create_pipe_impl(ver, pipename.as_ref())
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.createPipe(Ljava/lang/String;)J",
    Between(JAVA_11, JAVA_21)
)]
pub fn create_pipe_windows_v11_v21_v1<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pipename = parameters.pop_reference()?;
    win_create_pipe_impl(1, pipename.as_ref())
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.enqueue(J[BILjava/lang/String;Ljava/lang/String;[Ljava/lang/Object;)V",
    Equal(JAVA_25)
)]
pub async fn enqueue<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let args = parameters.pop_reference()?;
    let pipename = parameters.pop_reference()?;
    let cmd = parameters.pop_reference()?;
    let ver = parameters.pop_int()?;
    let _stub = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;
    win_enqueue_impl(
        &thread,
        handle,
        ver,
        cmd.as_ref(),
        pipename.as_ref(),
        args.as_ref(),
    )
    .await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.enqueue(J[BLjava/lang/String;Ljava/lang/String;[Ljava/lang/Object;)V",
    Between(JAVA_11, JAVA_21)
)]
pub async fn enqueue_windows_v11_v21_v1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let args = parameters.pop_reference()?;
    let pipename = parameters.pop_reference()?;
    let cmd = parameters.pop_reference()?;
    let _stub = parameters.pop_reference()?;
    let handle = parameters.pop_long()?;
    win_enqueue_impl(
        &thread,
        handle,
        1,
        cmd.as_ref(),
        pipename.as_ref(),
        args.as_ref(),
    )
    .await
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.generateStub()[B",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn generate_stub<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let stub: Vec<i8> = vec![0xC3u8.cast_signed()];
    Ok(Some(Value::try_new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(stub),
    )?))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.init()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init<T: Thread + 'static>(thread: Arc<T>, _parameters: Parameters) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AttachState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.openProcess(I)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn open_process<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use crate::sun::tools::attach::listener::WindowsProcessEntry;
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_INVALID_PARAMETER, GetLastError,
        HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, IsWow64Process, OpenProcess, PROCESS_ALL_ACCESS,
    };

    let pid = parameters.pop_int()?;
    if pid <= 0 {
        return Err(IoException("no such process".to_string()).into());
    }
    let pid_u32 = pid.cast_unsigned();
    #[expect(unsafe_code, reason = "query current Windows process ID")]
    // SAFETY: `GetCurrentProcessId` is a lock-free Win32 query.
    let current_pid = unsafe { GetCurrentProcessId() };
    let is_self = pid_u32 == current_pid;

    #[expect(unsafe_code, reason = "open Windows process handle for Attach API")]
    // SAFETY: Win32 handle duplication / `OpenProcess` with immediate error checking.
    let (handle, last_err) = unsafe {
        if is_self {
            let cur = GetCurrentProcess();
            let mut dup: HANDLE = std::ptr::null_mut();
            let ok = DuplicateHandle(cur, cur, cur, &raw mut dup, 0, 0, DUPLICATE_SAME_ACCESS);
            if ok == 0 {
                (std::ptr::null_mut(), GetLastError())
            } else {
                (dup, 0)
            }
        } else {
            let h = OpenProcess(PROCESS_ALL_ACCESS, 0, pid_u32);
            if h.is_null() {
                (std::ptr::null_mut(), GetLastError())
            } else {
                (h, 0)
            }
        }
    };
    if handle.is_null() {
        if last_err == ERROR_INVALID_PARAMETER {
            return Err(IoException("no such process".to_string()).into());
        }
        return Err(IoException(format!(
            "OpenProcess(pid={pid}) failed; LastError=0x{last_err:x}"
        ))
        .into());
    }

    // Reject 32-bit WOW64 target processes from 64-bit host (matches OpenJDK).
    let mut is_wow64 = 0i32;
    #[expect(unsafe_code, reason = "check WOW64 status of opened target process")]
    // SAFETY: `handle` is a valid non-null Windows process handle.
    let wow_ok = unsafe { IsWow64Process(handle, &raw mut is_wow64) };
    if wow_ok != 0 && is_wow64 != 0 {
        #[expect(unsafe_code, reason = "close WOW64 process handle before throwing")]
        // SAFETY: closing rejected handle.
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(throw_attach_exception(
            &thread,
            "com/sun/tools/attach/AttachNotSupportedException",
            "Unable to attach to 32-bit process running under WOW64",
        )
        .await);
    }

    let handle_i64 = handle_to_i64(handle);
    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    state.processes.write().insert(
        handle_i64,
        WindowsProcessEntry {
            pid: pid_u32,
            is_self,
        },
    );
    Ok(Some(Value::Long(handle_i64)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.readPipe(J[BII)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn read_pipe<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, GetLastError, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;

    let ba_len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let Some(ba_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("buffer is null".to_string())).into());
    };
    let h_pipe = parameters.pop_long()?;

    let arr_len = ba_obj.as_bytes()?.len();
    let (Ok(off_u), Ok(len_u)) = (usize::try_from(off), usize::try_from(ba_len)) else {
        return Err(IndexOutOfBoundsException {
            index: off,
            size: i32::try_from(arr_len).unwrap_or(i32::MAX),
        }
        .into());
    };
    if off_u.checked_add(len_u).is_none_or(|end| end > arr_len) {
        return Err(IndexOutOfBoundsException {
            index: off,
            size: i32::try_from(arr_len).unwrap_or(i32::MAX),
        }
        .into());
    }
    if len_u == 0 {
        return Ok(Some(Value::Int(0)));
    }

    let handle_raw = i64_to_handle_usize(h_pipe);
    let to_read = u32::try_from(len_u.min(4096)).unwrap_or(4096);
    let read_res = tokio::task::spawn_blocking(move || {
        let mut tmp = vec![0u8; to_read as usize];
        let mut read = 0u32;
        #[expect(unsafe_code, reason = "read from Windows named pipe via ReadFile")]
        // SAFETY: `tmp` has capacity `to_read` and `handle_raw` is a valid pipe handle.
        let ok = unsafe {
            ReadFile(
                handle_raw as HANDLE,
                tmp.as_mut_ptr(),
                to_read,
                &raw mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            #[expect(unsafe_code, reason = "query GetLastError after ReadFile")]
            // SAFETY: query thread-local error immediately after `ReadFile` failure.
            let err = unsafe { GetLastError() };
            if err == ERROR_BROKEN_PIPE {
                return Ok(None);
            }
            return Err(err);
        }
        if read == 0 {
            return Ok(None);
        }
        tmp.truncate(read as usize);
        Ok(Some(tmp))
    })
    .await
    .map_err(|e| IoException(format!("ReadFile join: {e}")))?;

    match read_res {
        Err(err) => Err(IoException(format!("ReadFile failed (error={err})")).into()),
        Ok(None) => Ok(Some(Value::Int(-1))),
        Ok(Some(bytes)) => {
            let n = bytes.len();
            let mut dst = ba_obj.as_bytes_mut()?;
            if let Some(slice) = dst.get_mut(off_u..off_u + n) {
                for (slot, b) in slice.iter_mut().zip(bytes) {
                    *slot = b;
                }
            }
            Ok(Some(Value::Int(i32::try_from(n).unwrap_or(i32::MAX))))
        }
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/tools/attach/VirtualMachineImpl.writePipe(J[BII)V",
    Equal(JAVA_25)
)]
pub async fn write_pipe<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::WriteFile;

    let length = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let Some(buf_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("buffer is null".to_string())).into());
    };
    let h_pipe = parameters.pop_long()?;

    let payload = {
        let bytes = buf_obj.as_bytes()?;
        let (Ok(off_u), Ok(len_u)) = (usize::try_from(offset), usize::try_from(length)) else {
            return Err(IndexOutOfBoundsException {
                index: offset,
                size: i32::try_from(bytes.len()).unwrap_or(i32::MAX),
            }
            .into());
        };
        let Some(slice) = off_u
            .checked_add(len_u)
            .and_then(|end| bytes.get(off_u..end))
        else {
            return Err(IndexOutOfBoundsException {
                index: offset,
                size: i32::try_from(bytes.len()).unwrap_or(i32::MAX),
            }
            .into());
        };
        slice.to_vec()
    };

    let handle_raw = i64_to_handle_usize(h_pipe);
    let res = tokio::task::spawn_blocking(move || {
        let mut pos = 0usize;
        while pos < payload.len() {
            let mut written = 0u32;
            let rem = u32::try_from(payload.len() - pos).unwrap_or(u32::MAX);
            #[expect(unsafe_code, reason = "write to Windows named pipe via WriteFile")]
            // SAFETY: `payload` at `pos..` has at least `rem` valid bytes.
            let ok = unsafe {
                WriteFile(
                    handle_raw as HANDLE,
                    payload.as_ptr().add(pos),
                    rem,
                    &raw mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                #[expect(unsafe_code, reason = "query GetLastError after WriteFile")]
                // SAFETY: query thread-local error immediately after `WriteFile` failure.
                let err = unsafe { GetLastError() };
                return Err(err);
            }
            pos += written as usize;
        }
        Ok(())
    })
    .await
    .map_err(|e| IoException(format!("WriteFile join: {e}")))?;

    if let Err(err) = res {
        return Err(IoException(format!("WriteFile failed (error={err})")).into());
    }
    Ok(None)
}

#[cfg(target_os = "windows")]
pub use close_pipe as close_pipe_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use close_process as close_process_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use connect_pipe as connect_pipe_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use create_pipe as create_pipe_windows_v25;

#[cfg(target_os = "windows")]
pub use create_pipe_windows_v11_v21_v1 as create_pipe_windows_v11_v21_v2;

#[cfg(target_os = "windows")]
pub use enqueue as enqueue_windows_v25;

#[cfg(target_os = "windows")]
pub use enqueue_windows_v11_v21_v1 as enqueue_windows_v11_v21_v2;

#[cfg(target_os = "windows")]
pub use generate_stub as generate_stub_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use init as init_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use open_process as open_process_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use read_pipe as read_pipe_windows_ge_v11;

#[cfg(target_os = "windows")]
pub use write_pipe as write_pipe_windows_v25;

#[cfg(all(test, target_family = "unix"))]
mod tests {
    use super::*;

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_unix_socket_round_trip_and_permissions() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::{JavaObject, VM};
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (vm, thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir()?;
        let sock_path = dir.path().join("attach_test.sock");
        let listener = tokio::net::UnixListener::bind(&sock_path)?;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

        let path_val = sock_path
            .to_string_lossy()
            .as_ref()
            .to_object(&thread)
            .await?;
        assert!(
            check_permissions(Arc::clone(&thread), Parameters::new(vec![path_val.clone()]))?
                .is_none()
        );

        // Reject overly permissive socket (0o644)
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o644))?;
        assert!(
            check_permissions(Arc::clone(&thread), Parameters::new(vec![path_val.clone()]))
                .is_err()
        );
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

        // Reject regular file
        let reg_path = dir.path().join("regular.txt");
        std::fs::write(&reg_path, b"hi")?;
        let reg_val = reg_path
            .to_string_lossy()
            .as_ref()
            .to_object(&thread)
            .await?;
        assert!(check_permissions(Arc::clone(&thread), Parameters::new(vec![reg_val])).is_err());

        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 5];
            s.read_exact(&mut buf).await.expect("read");
            assert_eq!(&buf, b"hello");
            s.write_all(b"world").await.expect("write");
        });

        let fd = socket(Arc::clone(&thread), Parameters::default())?
            .expect("fd")
            .as_i32()?;
        assert!(fd > 0);
        connect(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(fd), path_val]),
        )
        .await?;

        let tx: Vec<i8> = b"hello".iter().map(|b| b.cast_signed()).collect();
        let tx_arr = Value::new_object(vm.garbage_collector(), Reference::from(tx));
        write(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(fd), tx_arr, Value::Int(0), Value::Int(5)]),
        )
        .await?;

        let rx_arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i8; 16]));
        let n = read(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Int(fd),
                rx_arr.clone(),
                Value::Int(0),
                Value::Int(16),
            ]),
        )
        .await?
        .expect("count")
        .as_i32()?;
        assert_eq!(n, 5);
        let got: Vec<u8> = rx_arr
            .as_byte_vec_ref()?
            .iter()
            .take(5)
            .map(|b| b.cast_unsigned())
            .collect();
        assert_eq!(&got, b"world");

        let eof = read(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(fd), rx_arr, Value::Int(0), Value::Int(16)]),
        )
        .await?
        .expect("eof")
        .as_i32()?;
        assert_eq!(eof, -1);

        close(thread, Parameters::new(vec![Value::Int(fd)])).await?;
        server.await.expect("server task");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn test_macos_temp_dir_and_attach_file() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let tmp = get_temp_dir(Arc::clone(&thread), Parameters::default())
            .await?
            .expect("temp dir")
            .as_string()?;
        assert_ne!(tmp, "");
        assert!(std::path::Path::new(&tmp).is_dir());

        let dir = tempfile::tempdir()?;
        let attach_file = dir.path().join(".attach_pid_test");
        let path_val = attach_file
            .to_string_lossy()
            .as_ref()
            .to_object(&thread)
            .await?;
        create_attach_file_0(Arc::clone(&thread), Parameters::new(vec![path_val.clone()]))?;
        assert!(attach_file.exists());
        // Duplicate create must fail (`O_EXCL`)
        assert!(
            create_attach_file_0(Arc::clone(&thread), Parameters::new(vec![path_val])).is_err()
        );
        // Null path must fail
        assert!(create_attach_file_0(thread, Parameters::new(vec![Value::Object(None)])).is_err());
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn test_self_attach_listener_v1_and_v2_protocol() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (_vm, thread) = crate::test::thread().await?;
        let self_pid = i32::try_from(std::process::id()).unwrap_or(0);

        #[cfg(target_os = "macos")]
        {
            let ready = check_catches_and_send_quit_to(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(self_pid), Value::from(true)]),
            )
            .await?;
            assert_eq!(ready, Some(Value::from(true)));
        }
        #[cfg(target_os = "linux")]
        {
            send_quit_to(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(self_pid)]),
            )
            .await?;
        }

        #[cfg(target_os = "macos")]
        let temp_dir = darwin_temp_dir();
        #[cfg(target_os = "linux")]
        let temp_dir = "/tmp".to_string();

        let sock_path = std::path::PathBuf::from(&temp_dir).join(format!(".java_pid{self_pid}"));
        assert!(sock_path.exists());

        // 1. API v1: `jcmd VM.version`
        let mut s1 = tokio::net::UnixStream::connect(&sock_path).await?;
        s1.write_all(b"1\0jcmd\0VM.version\0\0\0").await?;
        let mut resp1 = String::new();
        s1.read_to_string(&mut resp1).await?;
        assert!(
            resp1.starts_with("0\n"),
            "unexpected v1 jcmd response: {resp1}"
        );
        assert!(resp1.contains("Ristretto JVM"), "missing version: {resp1}");

        // 2. API v1: `getversion options`
        let mut s2 = tokio::net::UnixStream::connect(&sock_path).await?;
        s2.write_all(b"1\0getversion\0options\0\0\0").await?;
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).await?;
        assert_eq!(resp2, "0\n2 streaming\n");

        // 3. API v2: `printflag PrintGC` & `setflag PrintGC 1`
        let mut s3 = tokio::net::UnixStream::connect(&sock_path).await?;
        let payload = b"printflag\0PrintGC\0";
        let frame = format!("2\0{}\0", payload.len());
        s3.write_all(frame.as_bytes()).await?;
        s3.write_all(payload).await?;
        let mut resp3 = String::new();
        s3.read_to_string(&mut resp3).await?;
        assert!(
            resp3.starts_with("0\n-XX:"),
            "unexpected v2 printflag: {resp3}"
        );

        // 4. API v1: `properties`
        let mut s4 = tokio::net::UnixStream::connect(&sock_path).await?;
        s4.write_all(b"1\0properties\0\0\0\0").await?;
        let mut resp4 = String::new();
        s4.read_to_string(&mut resp4).await?;
        assert!(
            resp4.starts_with("0\n"),
            "unexpected properties response: {resp4}"
        );
        assert!(
            resp4.contains("java.version"),
            "missing java.version: {resp4}"
        );

        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_unix_permissions_connect_and_send_quit_errors() -> Result<()> {
        use ristretto_types::JavaObject;

        let (_vm, thread) = crate::test::thread().await?;
        assert!(
            check_permissions(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Object(None)])
            )
            .is_err()
        );
        let missing = "/nonexistent/attach_sock_xyz".to_object(&thread).await?;
        assert!(
            check_permissions(Arc::clone(&thread), Parameters::new(vec![missing.clone()])).is_err()
        );

        assert!(
            connect(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(999), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            connect(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(999), missing.clone()]),
            )
            .await
            .is_err()
        );
        let fd = socket(Arc::clone(&thread), Parameters::default())?
            .expect("fd")
            .as_i32()?;
        assert!(
            connect(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(fd), missing]),
            )
            .await
            .is_err()
        );
        let tmp_file = tempfile::NamedTempFile::new()?;
        let reg_val = tmp_file
            .path()
            .to_string_lossy()
            .as_ref()
            .to_object(&thread)
            .await?;
        assert!(
            connect(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(fd), reg_val]),
            )
            .await
            .is_err()
        );
        close(Arc::clone(&thread), Parameters::new(vec![Value::Int(fd)])).await?;

        #[cfg(target_os = "linux")]
        {
            assert!(
                send_quit_to(thread, Parameters::new(vec![Value::Int(i32::MAX)]))
                    .await
                    .is_err()
            );
        }
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_unix_read_and_write_error_paths() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::VM;

        let (vm, thread) = crate::test::thread().await?;
        let fd = socket(Arc::clone(&thread), Parameters::default())?
            .expect("fd")
            .as_i32()?;
        let buf = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i8; 4]));

        for (b, off, len) in [
            (Value::Object(None), 0, 1),
            (buf.clone(), -1, 1),
            (buf.clone(), 2, 5),
            (buf.clone(), 0, 2),
        ] {
            assert!(
                read(
                    Arc::clone(&thread),
                    Parameters::new(vec![
                        Value::Int(fd),
                        b.clone(),
                        Value::Int(off),
                        Value::Int(len)
                    ]),
                )
                .await
                .is_err()
            );
            assert!(
                write(
                    Arc::clone(&thread),
                    Parameters::new(vec![Value::Int(fd), b, Value::Int(off), Value::Int(len)]),
                )
                .await
                .is_err()
            );
        }

        assert_eq!(
            Some(Value::Int(0)),
            read(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(fd), buf, Value::Int(0), Value::Int(0)]),
            )
            .await?
        );
        close(thread, Parameters::new(vec![Value::Int(fd)])).await?;
        Ok(())
    }
}
