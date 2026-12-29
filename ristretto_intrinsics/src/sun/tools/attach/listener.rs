//! In-process Attach Listener and wire protocol (API v1 and v2) dispatcher for `sun.tools.attach`.
//!
//! Enables `VirtualMachine.attach(selfPid)` across Linux, macOS, and Windows (JDK 11–25) by
//! accepting connections on `.java_pid<pid>` (Unix) or Windows named pipes and dispatching
//! `getversion`, `load`, `properties`, `agentProperties`, `jcmd`, `threaddump`, `datadump`,
//! `inspectheap`, `setflag`, and `printflag` against the live VM.

use crate::management::dcmd;
use crate::management::state::{ManagementState, VmFlagOrigin, VmFlagValue};
#[cfg(target_family = "unix")]
use portable_atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use ristretto_classloader::{Object, Value};
use ristretto_gc::sync::RwLock;
#[cfg(target_family = "unix")]
use ristretto_types::JavaError::IoException;
use ristretto_types::{JavaObject, Result, Thread, VM};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Weak};

/// Maximum API v2 command frame payload accepted by the Attach Listener (1 MiB).
const MAX_V2_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Process-wide generation counter guarding ownership of `.java_pid<pid>` across parallel VMs.
#[cfg(target_family = "unix")]
static LISTENER_GEN: AtomicU64 = AtomicU64::new(1);
/// Serializes bind/unlink transitions on `.java_pid<pid>` within the same host process.
#[cfg(target_family = "unix")]
static LISTENER_BIND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Installs a no-op `SIGQUIT` handler if the process currently has `SIG_DFL`.
///
/// On Linux JDK 21 and 25, `VirtualMachineImpl.checkCatchesAndSendQuitTo` inspects
/// `/proc/<pid>/status` (`SigCgt` bit 2) before calling native `sendQuitTo(pid)`.
#[cfg(target_family = "unix")]
pub(crate) fn ensure_sigquit_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        extern "C" fn attach_sigquit_handler(_sig: libc::c_int) {}
        #[expect(
            unsafe_code,
            reason = "register no-op SIGQUIT handler so Linux self-attach sees SigCgt set"
        )]
        // SAFETY: `sigaction` with a valid zeroed `libc::sigaction` struct only queries and
        // replaces `SIG_DFL` for `SIGQUIT` with a signal-safe empty C function.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGQUIT, std::ptr::null(), &raw mut old) == 0
                && old.sa_sigaction == libc::SIG_DFL
            {
                let mut new_act: libc::sigaction = std::mem::zeroed();
                new_act.sa_sigaction = attach_sigquit_handler as *const () as usize;
                new_act.sa_flags = libc::SA_RESTART;
                let _ = libc::sigemptyset(&raw mut new_act.sa_mask);
                let _ = libc::sigaction(libc::SIGQUIT, &raw const new_act, std::ptr::null_mut());
            }
        }
    });
}

#[cfg(target_family = "unix")]
pub(crate) enum AttachSocket {
    Unbound,
    Connected(Arc<tokio::sync::Mutex<tokio::net::UnixStream>>),
}

#[cfg(target_family = "unix")]
struct UnixListenerGuard {
    generation: u64,
    socket_path: std::path::PathBuf,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(target_family = "unix")]
impl Drop for UnixListenerGuard {
    fn drop(&mut self) {
        self.task.abort();
        if LISTENER_GEN.load(Ordering::Acquire) == self.generation {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowsProcessEntry {
    pub(crate) pid: u32,
    pub(crate) is_self: bool,
}

/// Per-VM Attach API socket, process handle, and listener registry stored in `ResourceManager`.
pub(crate) struct AttachState {
    #[cfg(target_family = "unix")]
    next_fd: AtomicI32,
    #[cfg(target_family = "unix")]
    pub(crate) sockets: RwLock<HashMap<i32, AttachSocket>>,
    #[cfg(target_family = "unix")]
    listener: tokio::sync::Mutex<Option<UnixListenerGuard>>,
    #[cfg(target_family = "unix")]
    listener_active: AtomicBool,
    #[cfg(target_os = "windows")]
    pub(crate) processes: RwLock<HashMap<i64, WindowsProcessEntry>>,
}

impl Default for AttachState {
    fn default() -> Self {
        Self {
            #[cfg(target_family = "unix")]
            next_fd: AtomicI32::new(10),
            #[cfg(target_family = "unix")]
            sockets: RwLock::new(HashMap::new()),
            #[cfg(target_family = "unix")]
            listener: tokio::sync::Mutex::new(None),
            #[cfg(target_family = "unix")]
            listener_active: AtomicBool::new(false),
            #[cfg(target_os = "windows")]
            processes: RwLock::new(HashMap::new()),
        }
    }
}

impl AttachState {
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    #[cfg(target_family = "unix")]
    pub(crate) fn has_active_listener(&self) -> bool {
        self.listener_active.load(Ordering::Acquire)
    }

    #[cfg(target_family = "unix")]
    pub(crate) fn allocate_socket(&self) -> i32 {
        let fd = self.next_fd.fetch_add(1, Ordering::Relaxed);
        self.sockets.write().insert(fd, AttachSocket::Unbound);
        fd
    }
}

/// Parsed Attach wire command (API v1 or API v2).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AttachRequest {
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
}

/// Parses an API v1 or v2 request frame from an async byte reader.
///
/// Returns `Ok(None)` on an immediate EOF (connectivity probe), or `Err(101)` on unsupported
/// wire protocol versions.
#[cfg(target_family = "unix")]
async fn read_unix_request(
    stream: &mut tokio::net::UnixStream,
) -> std::result::Result<Option<AttachRequest>, u32> {
    use tokio::io::AsyncReadExt;

    async fn read_nul_string(stream: &mut tokio::net::UnixStream) -> Option<String> {
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match stream.read(&mut byte).await {
                Ok(0) => {
                    return if buf.is_empty() {
                        None
                    } else {
                        Some(String::from_utf8_lossy(&buf).into_owned())
                    };
                }
                Ok(_) => {
                    if byte[0] == 0 {
                        return Some(String::from_utf8_lossy(&buf).into_owned());
                    }
                    if buf.len() < MAX_V2_PAYLOAD_BYTES {
                        buf.push(byte[0]);
                    }
                }
                Err(_) => return None,
            }
        }
    }

    let Some(version) = read_nul_string(stream).await else {
        return Ok(None);
    };
    match version.as_str() {
        "1" => {
            let Some(command) = read_nul_string(stream).await else {
                return Ok(None);
            };
            let arg0 = read_nul_string(stream).await.unwrap_or_default();
            let arg1 = read_nul_string(stream).await.unwrap_or_default();
            let arg2 = read_nul_string(stream).await.unwrap_or_default();
            Ok(Some(AttachRequest {
                command,
                args: vec![arg0, arg1, arg2],
            }))
        }
        "2" => {
            let Some(size_str) = read_nul_string(stream).await else {
                return Err(101);
            };
            let Ok(payload_size) = size_str.parse::<usize>() else {
                return Err(101);
            };
            if payload_size > MAX_V2_PAYLOAD_BYTES {
                return Err(101);
            }
            let mut payload = vec![0u8; payload_size];
            if stream.read_exact(&mut payload).await.is_err() {
                return Ok(None);
            }
            parse_v2_payload(&payload).map(Some).ok_or(101)
        }
        _ => Err(101),
    }
}

/// Parses an API v2 NUL-delimited payload (`<cmd>[ <opts>]\0<arg0>\0...`).
pub(crate) fn parse_v2_payload(payload: &[u8]) -> Option<AttachRequest> {
    let trimmed = payload.strip_suffix(b"\0").unwrap_or(payload);
    let mut segments = trimmed
        .split(|&b| b == 0)
        .map(|s| String::from_utf8_lossy(s).into_owned());
    let first = segments.next()?;
    let command = first.split(' ').next().unwrap_or("").to_string();
    if command.is_empty() {
        return None;
    }
    let args: Vec<String> = segments.collect();
    Some(AttachRequest { command, args })
}

/// Ensures the per-VM Unix domain socket Attach Listener is running at `{temp_dir}/.java_pid{pid}`.
#[cfg(target_family = "unix")]
pub(crate) async fn ensure_unix_listener<T: Thread + 'static>(
    thread: &Arc<T>,
    temp_dir: &str,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let vm = thread.vm()?;
    let state = AttachState::for_vm(vm.as_ref())?;
    let mut guard = state.listener.lock().await;
    let pid = std::process::id();
    let socket_path = std::path::PathBuf::from(temp_dir).join(format!(".java_pid{pid}"));

    if let Some(existing) = guard.as_ref()
        && existing.socket_path == socket_path
        && socket_path.exists()
        && !existing.task.is_finished()
    {
        return Ok(());
    }

    let (listener, generation) = {
        let _lock = LISTENER_BIND_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = std::fs::remove_file(&socket_path);
        let listener = tokio::net::UnixListener::bind(&socket_path)
            .map_err(|e| IoException(format!("bind {}: {e}", socket_path.display())))?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| IoException(format!("chmod {}: {e}", socket_path.display())))?;
        let generation = LISTENER_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        (listener, generation)
    };

    let weak_vm: Weak<T::Vm> = Arc::downgrade(&vm);
    let task = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let weak_vm = weak_vm.clone();
            tokio::spawn(async move {
                let response = match read_unix_request(&mut stream).await {
                    Ok(None) => return, // Connectivity probe
                    Ok(Some(req)) => dispatch_request(&weak_vm, req).await,
                    Err(code) => format!("{code}\n").into_bytes(),
                };
                let _ = stream.write_all(&response).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    *guard = Some(UnixListenerGuard {
        generation,
        socket_path,
        task,
    });
    state.listener_active.store(true, Ordering::Release);
    Ok(())
}

/// Dispatches an Attach request against `weak_vm` on a temporary `"Attach Listener"` VM thread.
#[expect(
    clippy::too_many_lines,
    reason = "central command dispatcher for all HotSpot Attach protocol commands"
)]
pub(crate) async fn dispatch_request<V: VM + 'static>(
    weak_vm: &Weak<V>,
    req: AttachRequest,
) -> Vec<u8> {
    let Some(vm) = weak_vm.upgrade() else {
        return b"1\nVM has shut down\n".to_vec();
    };
    let arg = |idx: usize| -> &str { req.args.get(idx).map_or("", String::as_str) };

    match req.command.as_str() {
        "getversion" => {
            if arg(0) == "options" {
                b"0\n2 streaming\n".to_vec()
            } else {
                b"0\n2\n".to_vec()
            }
        }
        "printflag" => {
            let name = arg(0);
            let Ok(mgmt) = ManagementState::for_vm(vm.as_ref()) else {
                return b"1\nmanagement state unavailable\n".to_vec();
            };
            let table = mgmt.flags.read();
            let line = table.get(name).map_or_else(
                || format!("no such flag '{name}'\n"),
                |entry| match &entry.value {
                    VmFlagValue::Bool(true) => format!("-XX:+{}\n", entry.name),
                    VmFlagValue::Bool(false) => format!("-XX:-{}\n", entry.name),
                    VmFlagValue::Long(v) => format!("-XX:{}={v}\n", entry.name),
                    VmFlagValue::Double(v) => format!("-XX:{}={v}\n", entry.name),
                    VmFlagValue::String(v) => format!("-XX:{}={v}\n", entry.name),
                },
            );
            format!("0\n{line}").into_bytes()
        }
        "setflag" => {
            let name = arg(0);
            let raw_val = arg(1);
            let Ok(mgmt) = ManagementState::for_vm(vm.as_ref()) else {
                return b"1\nmanagement state unavailable\n".to_vec();
            };
            let mut table = mgmt.flags.write();
            let Some(entry) = table.get_mut(name) else {
                return format!("1\nFlag '{name}' does not exist\n").into_bytes();
            };
            if !entry.writeable {
                return format!("1\nFlag '{name}' is not writeable\n").into_bytes();
            }
            let updated = match &entry.value {
                VmFlagValue::Bool(_) => match raw_val {
                    "1" | "true" | "TRUE" => Some(VmFlagValue::Bool(true)),
                    "0" | "false" | "FALSE" => Some(VmFlagValue::Bool(false)),
                    _ => None,
                },
                VmFlagValue::Long(_) => raw_val.parse::<i64>().ok().map(VmFlagValue::Long),
                VmFlagValue::Double(_) => raw_val.parse::<f64>().ok().map(VmFlagValue::Double),
                VmFlagValue::String(_) => Some(VmFlagValue::String(raw_val.to_string())),
            };
            let Some(new_val) = updated else {
                return format!("1\nInvalid value '{raw_val}' for flag '{name}'\n").into_bytes();
            };
            if name == "PrintGC"
                && let VmFlagValue::Bool(verbose) = new_val
            {
                vm.garbage_collector().set_verbose(verbose);
            }
            entry.value = new_val;
            entry.origin = VmFlagOrigin::Management;
            b"0\n".to_vec()
        }
        "dumpheap" => b"1\nHeap dump via attach is not supported\n".to_vec(),
        "load" | "properties" | "agentProperties" | "jcmd" | "threaddump" | "datadump"
        | "inspectheap" => {
            let Ok(attach_thread) = create_attach_thread(&vm).await else {
                return b"1\nFailed to create attach worker thread\n".to_vec();
            };
            match req.command.as_str() {
                "load" => dispatch_load(&attach_thread, arg(0), arg(2)).await,
                "properties" => dispatch_properties(&vm, &attach_thread, false).await,
                "agentProperties" => dispatch_properties(&vm, &attach_thread, true).await,
                "jcmd" => {
                    let cmd_line = req
                        .args
                        .iter()
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ");
                    match dcmd::execute_command_string(&attach_thread, &cmd_line).await {
                        Ok(out) => format!("0\n{out}").into_bytes(),
                        Err(e) => format!("1\n{e}\n").into_bytes(),
                    }
                }
                "threaddump" => {
                    match dcmd::execute_command_string(&attach_thread, "Thread.print").await {
                        Ok(out) => format!("0\n{out}").into_bytes(),
                        Err(e) => format!("1\n{e}\n").into_bytes(),
                    }
                }
                "datadump" => {
                    if let Ok(out) =
                        dcmd::execute_command_string(&attach_thread, "Thread.print").await
                    {
                        let stderr = vm.stderr();
                        let mut writer = stderr.lock().await;
                        let _ = writer.write_all(out.as_bytes());
                    }
                    b"0\n".to_vec()
                }
                "inspectheap" => {
                    if req.args.iter().any(|a| a.contains("-live")) {
                        let _ = vm.garbage_collector().collect_full();
                    }
                    match dcmd::execute_command_string(&attach_thread, "GC.heap_info").await {
                        Ok(out) => format!("0\n{out}").into_bytes(),
                        Err(e) => format!("1\n{e}\n").into_bytes(),
                    }
                }
                _ => b"1\nUnsupported command\n".to_vec(),
            }
        }
        other => format!("1\nCommand {other} is not supported\n").into_bytes(),
    }
}

async fn create_attach_thread<V: VM + 'static>(vm: &Arc<V>) -> Result<Arc<V::ThreadType>> {
    let tid = vm.next_thread_id()?;
    let thread = vm.create_thread(tid)?;
    if thread.java_object().await.is_null() {
        let thread_class = thread.class("java/lang/Thread").await?;
        let mut java_thread = Object::new(thread_class)?;
        let _ = java_thread.set_value("tid", Value::Long(tid.cast_signed()));
        let name = "Attach Listener".to_object(&thread).await?;
        let _ = java_thread.set_value("name", name);
        let val = Value::try_from_object_async(vm.garbage_collector(), java_thread).await?;
        thread.set_java_object(val).await;
    }
    Ok(thread)
}

async fn dispatch_load<T: Thread + 'static>(
    thread: &Arc<T>,
    agent_lib: &str,
    options_arg: &str,
) -> Vec<u8> {
    if agent_lib != "instrument" {
        return format!("0\nNative JVMTI agent library loading is not supported: {agent_lib}\n")
            .into_bytes();
    }
    let (jar_path, agent_opts) = if Path::new(options_arg).exists() {
        (options_arg, None)
    } else if let Some((jar, opts)) = options_arg.split_once('=') {
        (jar, Some(opts))
    } else {
        (options_arg, None)
    };
    if !Path::new(jar_path).exists() {
        return b"0\nreturn code: 100\n".to_vec();
    }
    match thread.load_agent(jar_path, agent_opts, true).await {
        Ok(()) => b"0\nreturn code: 0\n".to_vec(),
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("Agent-Class") || msg.contains("manifest") || msg.contains("No such") {
                b"0\nreturn code: 100\n".to_vec()
            } else {
                b"0\nreturn code: 102\n".to_vec()
            }
        }
    }
}

fn escape_properties_key(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '=' | ':' | ' ' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

fn escape_properties_val(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.chars().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' ' if i == 0 => out.push_str("\\ "),
            c => out.push(c),
        }
    }
    out
}

async fn dispatch_properties<V: VM + 'static>(
    vm: &Arc<V>,
    thread: &Arc<V::ThreadType>,
    agent_props: bool,
) -> Vec<u8> {
    if let Ok(val) = crate::properties::serialized(thread, agent_props).await
        && let Ok(bytes) = val.as_byte_vec_ref()
    {
        let mut out = Vec::with_capacity(2 + bytes.len());
        out.extend_from_slice(b"0\n");
        out.extend(bytes.iter().map(|b| b.cast_unsigned()));
        return out;
    }

    let mut body = String::from("0\n");
    if agent_props {
        if let Some(cmd) = vm.system_properties().get("sun.java.command") {
            let _ = writeln!(body, "sun.java.command={}", escape_properties_val(cmd));
        }
    } else {
        let mut merged: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        if let Ok(sys_props) = crate::properties::system(thread).await {
            for (k, v) in sys_props {
                if let Ok(s) = v.as_string() {
                    merged.insert(k.to_string(), s);
                }
            }
        }
        for (k, v) in vm.system_properties() {
            merged.insert(k.clone(), v.clone());
        }
        for (k, v) in merged {
            let _ = writeln!(
                body,
                "{}={}",
                escape_properties_key(&k),
                escape_properties_val(&v)
            );
        }
    }
    body.into_bytes()
}

/// Spawns a background self-attach worker on Windows that connects to the named pipe created by
/// `VirtualMachineImpl.createPipe`, reads v2 frames (or uses v1 `(cmd, args)`), dispatches the
/// command, writes the response, and closes the pipe handle.
#[cfg(target_os = "windows")]
#[expect(
    clippy::too_many_lines,
    reason = "Windows self-attach worker opens pipe, parses v2 frame, dispatches, and writes response"
)]
pub(crate) fn spawn_windows_self_attach<V: VM + 'static>(
    vm: &Arc<V>,
    version: i32,
    cmd: Option<String>,
    pipename: String,
    args: Vec<String>,
) {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, OPEN_EXISTING, ReadFile, WriteFile,
    };

    let weak_vm = Arc::downgrade(vm);
    tokio::spawn(async move {
        let wide_name: Vec<u16> = pipename.encode_utf16().chain(std::iter::once(0)).collect();
        let access = if version == 1 {
            GENERIC_WRITE
        } else {
            GENERIC_READ | GENERIC_WRITE
        };

        // Open client side of named pipe in a blocking task so `connectPipe` unblocks cleanly.
        let handle_raw = tokio::task::spawn_blocking(move || {
            #[expect(
                unsafe_code,
                reason = "Windows CreateFileW client open for self-attach pipe"
            )]
            // SAFETY: `wide_name` is a valid NUL-terminated UTF-16 pipe path.
            let h = unsafe {
                CreateFileW(
                    wide_name.as_ptr(),
                    access,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if h == INVALID_HANDLE_VALUE {
                0usize
            } else {
                h as usize
            }
        })
        .await
        .unwrap_or(0);

        if handle_raw == 0 {
            return;
        }

        let request = if version == 2 {
            tokio::task::spawn_blocking(move || {
                let h = handle_raw as windows_sys::Win32::Foundation::HANDLE;
                let read_nul = |h| -> Option<String> {
                    let mut buf = Vec::new();
                    let mut byte = [0u8; 1];
                    loop {
                        let mut read = 0u32;
                        #[expect(unsafe_code, reason = "Windows ReadFile for v2 attach frame")]
                        // SAFETY: valid open pipe handle and 1-byte stack buffer.
                        let ok = unsafe {
                            ReadFile(h, byte.as_mut_ptr(), 1, &raw mut read, std::ptr::null_mut())
                        };
                        if ok == 0 || read == 0 {
                            return None;
                        }
                        if byte[0] == 0 {
                            return Some(String::from_utf8_lossy(&buf).into_owned());
                        }
                        if buf.len() < MAX_V2_PAYLOAD_BYTES {
                            buf.push(byte[0]);
                        }
                    }
                };
                let ver_str = read_nul(h)?;
                if ver_str != "2" {
                    return None;
                }
                let size: usize = read_nul(h)?.parse().ok()?;
                if size > MAX_V2_PAYLOAD_BYTES {
                    return None;
                }
                let mut payload = vec![0u8; size];
                let mut total = 0usize;
                while total < size {
                    let mut read = 0u32;
                    let rem = u32::try_from(size - total).unwrap_or(u32::MAX);
                    #[expect(unsafe_code, reason = "Windows ReadFile for v2 attach payload")]
                    // SAFETY: `payload` slice at `total..size` is valid and within allocation.
                    let ok = unsafe {
                        ReadFile(
                            h,
                            payload.as_mut_ptr().add(total),
                            rem,
                            &raw mut read,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok == 0 || read == 0 {
                        return None;
                    }
                    total += read as usize;
                }
                parse_v2_payload(&payload)
            })
            .await
            .ok()
            .flatten()
        } else {
            cmd.map(|command| AttachRequest { command, args })
        };

        let response = match request {
            Some(req) => dispatch_request(&weak_vm, req).await,
            None => b"101\n".to_vec(),
        };

        let _ = tokio::task::spawn_blocking(move || {
            let h = handle_raw as windows_sys::Win32::Foundation::HANDLE;
            let mut offset = 0usize;
            while offset < response.len() {
                let mut written = 0u32;
                let rem = u32::try_from(response.len() - offset).unwrap_or(u32::MAX);
                #[expect(unsafe_code, reason = "Windows WriteFile for self-attach response")]
                // SAFETY: `response` slice at `offset..` is valid and within allocation.
                let ok = unsafe {
                    WriteFile(
                        h,
                        response.as_ptr().add(offset),
                        rem,
                        &raw mut written,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 || written == 0 {
                    break;
                }
                offset += written as usize;
            }
            #[expect(
                unsafe_code,
                reason = "Windows FlushFileBuffers and CloseHandle cleanup"
            )]
            // SAFETY: valid open pipe handle owned exclusively by this task.
            unsafe {
                let _ = FlushFileBuffers(h);
                let _ = CloseHandle(h);
            }
        })
        .await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::management::state::VmFlagEntry;

    #[test]
    fn test_parse_v2_payload_and_property_escaping() {
        assert_eq!(None, parse_v2_payload(b""));
        assert_eq!(None, parse_v2_payload(b"\0"));
        assert_eq!(
            Some(AttachRequest {
                command: "jcmd".to_string(),
                args: vec!["VM.version".to_string()],
            }),
            parse_v2_payload(b"jcmd -v\0VM.version\0")
        );
        assert_eq!(
            Some(AttachRequest {
                command: "properties".to_string(),
                args: Vec::new(),
            }),
            parse_v2_payload(b"properties")
        );

        assert_eq!(
            r"a\\b\nc\rd\te\=f\:g\ h",
            escape_properties_key("a\\b\nc\rd\te=f:g h")
        );
        assert_eq!(
            r"\ lead\\a\nb\rc\td e",
            escape_properties_val(" lead\\a\nb\rc\td e")
        );
        assert_eq!("plain", escape_properties_val("plain"));
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_read_unix_request_edge_cases() -> Result<()> {
        use tokio::io::AsyncWriteExt;

        // 1. Immediate EOF (connectivity probe)
        let (mut server, client) = tokio::net::UnixStream::pair()?;
        drop(client);
        assert_eq!(Ok(None), read_unix_request(&mut server).await);

        // 2. Non-NUL-terminated v1 version followed by EOF on command
        let (mut server, mut client) = tokio::net::UnixStream::pair()?;
        client.write_all(b"1").await?;
        drop(client);
        assert_eq!(Ok(None), read_unix_request(&mut server).await);

        // 3. Unsupported protocol version
        let (mut server, mut client) = tokio::net::UnixStream::pair()?;
        client.write_all(b"99\0").await?;
        drop(client);
        assert_eq!(Err(101), read_unix_request(&mut server).await);

        // 4. API v2 error cases: missing size, bad size, oversized, truncated, empty cmd
        for (input, expected) in [
            (b"2\0".as_slice(), Err(101)),
            (b"2\0notanumber\0".as_slice(), Err(101)),
            (b"2\x002000000\0".as_slice(), Err(101)),
            (b"2\x0010\0short".as_slice(), Ok(None)),
            (b"2\x001\0\0".as_slice(), Err(101)),
        ] {
            let (mut server, mut client) = tokio::net::UnixStream::pair()?;
            client.write_all(input).await?;
            drop(client);
            assert_eq!(expected, read_unix_request(&mut server).await);
        }
        Ok(())
    }

    #[cfg(target_family = "unix")]
    #[tokio::test]
    async fn test_ensure_unix_listener_idempotent_probe_and_drop() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        ensure_sigquit_handler();
        let (vm, thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir()?;
        let dir_str = dir.path().to_string_lossy().into_owned();

        // Nonexistent parent directory fails bind
        assert!(
            ensure_unix_listener(&thread, "/nonexistent/attach_dir_xyz")
                .await
                .is_err()
        );

        // Start listener, verify idempotent second call
        ensure_unix_listener(&thread, &dir_str).await?;
        ensure_unix_listener(&thread, &dir_str).await?;
        let state = AttachState::for_vm(vm.as_ref())?;
        assert!(state.has_active_listener());

        let sock_path = dir.path().join(format!(".java_pid{}", std::process::id()));
        // Connectivity probe (immediate close)
        let probe = tokio::net::UnixStream::connect(&sock_path).await?;
        drop(probe);
        // Unsupported version over socket returns "101\n"
        let mut bad = tokio::net::UnixStream::connect(&sock_path).await?;
        bad.write_all(b"99\0").await?;
        let mut resp = String::new();
        bad.read_to_string(&mut resp).await?;
        assert_eq!("101\n", resp);

        // Drop listener guard explicitly to exercise Drop impl
        let _ = state.listener.lock().await.take();
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_basic_and_unknown_commands() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let weak_vm = Arc::downgrade(&vm);

        let dead: Weak<ristretto_vm::VM> = Weak::new();
        let dead_resp = dispatch_request(
            &dead,
            AttachRequest {
                command: "getversion".to_string(),
                args: Vec::new(),
            },
        )
        .await;
        assert!(String::from_utf8_lossy(&dead_resp).contains("shut down"));

        let ver = dispatch_request(
            &weak_vm,
            AttachRequest {
                command: "getversion".to_string(),
                args: Vec::new(),
            },
        )
        .await;
        assert_eq!(b"0\n2\n", ver.as_slice());

        for cmd in ["dumpheap", "unknown_cmd"] {
            let resp = dispatch_request(
                &weak_vm,
                AttachRequest {
                    command: cmd.to_string(),
                    args: Vec::new(),
                },
            )
            .await;
            assert!(resp.starts_with(b"1\n"), "{cmd}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_printflag_and_setflag_variants() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let weak_vm = Arc::downgrade(&vm);

        {
            let mgmt = ManagementState::for_vm(vm.as_ref())?;
            let mut flags = mgmt.flags.write();
            for (name, value, writeable) in [
                ("TestLong", VmFlagValue::Long(42), true),
                ("TestDouble", VmFlagValue::Double(1.5), true),
                ("TestStr", VmFlagValue::String("init".to_string()), true),
                ("TestReadOnly", VmFlagValue::Bool(true), false),
            ] {
                flags.insert(
                    name.to_string(),
                    VmFlagEntry {
                        name: name.to_string(),
                        value,
                        writeable,
                        external: true,
                        origin: VmFlagOrigin::Default,
                    },
                );
            }
        }

        for flag in [
            "NoSuchFlag",
            "TestReadOnly",
            "TestLong",
            "TestDouble",
            "TestStr",
        ] {
            let out = dispatch_request(
                &weak_vm,
                AttachRequest {
                    command: "printflag".to_string(),
                    args: vec![flag.to_string()],
                },
            )
            .await;
            assert!(out.starts_with(b"0\n"));
        }

        for (name, val, expect_ok) in [
            ("Missing", "1", false),
            ("TestReadOnly", "0", false),
            ("PrintGC", "maybe", false),
            ("PrintGC", "1", true),
            ("PrintGC", "false", true),
            ("TestLong", "nan", false),
            ("TestLong", "99", true),
            ("TestDouble", "nan_x", false),
            ("TestDouble", "2.5", true),
            ("TestStr", "updated", true),
        ] {
            let out = dispatch_request(
                &weak_vm,
                AttachRequest {
                    command: "setflag".to_string(),
                    args: vec![name.to_string(), val.to_string()],
                },
            )
            .await;
            assert_eq!(expect_ok, out.starts_with(b"0\n"), "{name}={val}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_worker_commands_and_load() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let weak_vm = Arc::downgrade(&vm);

        // agentProperties, threaddump, datadump, inspectheap (-live and plain), failing jcmd
        for (cmd, args) in [
            ("agentProperties", vec![]),
            ("threaddump", vec![]),
            ("datadump", vec![]),
            ("inspectheap", vec!["-live".to_string()]),
            ("inspectheap", vec![]),
            ("jcmd", vec!["NoSuch.dcmd".to_string()]),
        ] {
            let out = dispatch_request(
                &weak_vm,
                AttachRequest {
                    command: cmd.to_string(),
                    args,
                },
            )
            .await;
            assert!(!out.is_empty(), "{cmd}");
        }

        // load: non-instrument lib, missing jar, missing jar with =opts, invalid existing jar
        let tmp_jar = tempfile::Builder::new().suffix(".jar").tempfile()?;
        let jar_path = tmp_jar.path().to_string_lossy().into_owned();
        for (lib, opt) in [
            ("jdwp", String::new()),
            ("instrument", "/nonexistent/missing.jar".to_string()),
            ("instrument", "/nonexistent/missing.jar=foo=bar".to_string()),
            ("instrument", jar_path.clone()),
            ("instrument", format!("{jar_path}=opt1")),
        ] {
            let out = dispatch_request(
                &weak_vm,
                AttachRequest {
                    command: "load".to_string(),
                    args: vec![lib.to_string(), "false".to_string(), opt],
                },
            )
            .await;
            assert!(out.starts_with(b"0\n"));
        }

        // Direct fallback test for dispatch_properties with a fresh attach thread
        let attach_thread = create_attach_thread(&vm).await?;
        let props = dispatch_properties(&vm, &attach_thread, false).await;
        assert!(props.starts_with(b"0\n"));
        let agent_props = dispatch_properties(&vm, &attach_thread, true).await;
        assert!(agent_props.starts_with(b"0\n"));
        Ok(())
    }
}
