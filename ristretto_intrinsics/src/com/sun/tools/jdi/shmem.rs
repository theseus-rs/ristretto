//! Windows JDI Shared Memory Transport (`dt_shmem`) core structures and ring-buffer IPC.
//!
//! Implements the exact shared-memory wire layout and host-endian JDWP packet framing used by
//! OpenJDK's `dt_shmem.dll` (`SharedMemoryTransport`, `SharedStream`, `SharedMemory`).

use ristretto_gc::sync::RwLock;
use ristretto_types::JavaError::{IoException, NullPointerException};
use ristretto_types::{Error, JavaObject, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_ABANDONED_0, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcessId, INFINITE, MUTEX_ALL_ACCESS, OpenEventW,
    OpenMutexW, OpenProcess, ReleaseMutex, SetEvent, WaitForMultipleObjects,
};

pub(crate) const MAX_IPC_PREFIX: usize = 50;
pub(crate) const MAX_IPC_NAME: usize = 75;
pub(crate) const SHARED_BUFFER_SIZE: usize = 5000;
pub(crate) const DEFAULT_ADDRESS: &str = "javadebug";
pub(crate) const STATE_OPEN: u32 = 0xdeac;
pub(crate) const STATE_CLOSED: u32 = 0xdead;
const EVENT_ALL_ACCESS_MASK: u32 = 0x001F_0003;

/// Mapped under `<address>`, exact size `0xf8` (248 bytes).
#[repr(C)]
pub(crate) struct SharedMemoryTransportLayout {
    pub(crate) mutex_name: [u8; MAX_IPC_NAME],
    pub(crate) accept_event_name: [u8; MAX_IPC_NAME],
    pub(crate) attach_event_name: [u8; MAX_IPC_NAME],
    pub(crate) is_listening: u8,
    pub(crate) is_accepted: u8,
    pub(crate) _pad: [u8; 5],
    pub(crate) accepting_pid: i64,
    pub(crate) attaching_pid: i64,
}

/// Unidirectional circular buffer, exact size `0x1478` (5240 bytes).
#[repr(C)]
pub(crate) struct SharedStreamLayout {
    pub(crate) mutex_name: [u8; MAX_IPC_NAME],
    pub(crate) has_data_event_name: [u8; MAX_IPC_NAME],
    pub(crate) has_space_event_name: [u8; MAX_IPC_NAME],
    pub(crate) _pad0: [u8; 3],
    pub(crate) read_offset: i32,
    pub(crate) write_offset: i32,
    pub(crate) is_full: u8,
    pub(crate) buffer: [u8; SHARED_BUFFER_SIZE],
    pub(crate) _pad1: [u8; 3],
}

/// Mapped under `<address>.<attaching_pid>`, exact size `0x28f0` (10480 bytes).
#[repr(C)]
pub(crate) struct SharedMemoryLayout {
    pub(crate) to_client: SharedStreamLayout,
    pub(crate) to_server: SharedStreamLayout,
}

const _: () = assert!(std::mem::size_of::<SharedMemoryTransportLayout>() == 0xf8);
const _: () = assert!(std::mem::size_of::<SharedStreamLayout>() == 0x1478);
const _: () = assert!(std::mem::size_of::<SharedMemoryLayout>() == 0x28f0);

pub(crate) enum ShmemError {
    Timeout(&'static str),
    Io(String),
}

pub(crate) async fn map_shmem_error<T: Thread + 'static>(
    thread: &Arc<T>,
    err: ShmemError,
) -> Error {
    match err {
        ShmemError::Timeout(msg) => {
            if let Ok(msg_val) = msg.to_object(thread).await
                && let Ok(t) = thread
                    .object(
                        "com/sun/jdi/connect/TransportTimeoutException",
                        "Ljava/lang/String;",
                        &[msg_val],
                    )
                    .await
            {
                return Error::Throwable(t);
            }
            IoException(msg.to_string()).into()
        }
        ShmemError::Io(msg) => IoException(msg).into(),
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_c_name(dst: &mut [u8; MAX_IPC_NAME], name: &str) {
    dst.fill(0);
    for (slot, &b) in dst.iter_mut().take(MAX_IPC_NAME - 1).zip(name.as_bytes()) {
        *slot = b;
    }
}

fn read_c_name(src: &[u8; MAX_IPC_NAME]) -> String {
    let end = src.iter().position(|&b| b == 0).unwrap_or(src.len());
    String::from_utf8_lossy(src.get(..end).unwrap_or_default()).into_owned()
}

fn timeout_to_ms(timeout: i64) -> u32 {
    if timeout <= 0 {
        INFINITE
    } else {
        u32::try_from(timeout).unwrap_or(u32::MAX - 1)
    }
}

fn create_unique_mutex(base: &str) -> std::result::Result<(HANDLE, String), ShmemError> {
    for idx in 0..=20u32 {
        let candidate = if idx == 0 {
            format!("{base}.mutex")
        } else {
            format!("{base}.mutex.{idx}")
        };
        let wide = to_wide(&candidate);
        // SAFETY: `wide` is NUL-terminated UTF-16; returns a new or existing mutex handle.
        #[expect(unsafe_code, reason = "create Windows named mutex for dt_shmem")]
        let (h, err) = unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
            let err = GetLastError();
            (h, err)
        };
        if !h.is_null() {
            if err == ERROR_ALREADY_EXISTS {
                // SAFETY: closing colliding handle before retrying with suffix.
                #[expect(unsafe_code, reason = "close colliding mutex handle")]
                unsafe {
                    let _ = CloseHandle(h);
                }
                continue;
            }
            return Ok((h, candidate));
        }
    }
    Err(ShmemError::Io("CreateMutexW failed".to_string()))
}

fn create_unique_event(
    base: &str,
    suffix: &str,
) -> std::result::Result<(HANDLE, String), ShmemError> {
    for idx in 0..=20u32 {
        let candidate = if idx == 0 {
            format!("{base}.{suffix}")
        } else {
            format!("{base}.{suffix}.{idx}")
        };
        let wide = to_wide(&candidate);
        // SAFETY: `wide` is NUL-terminated UTF-16; creates an auto-reset unnamed-initial event.
        #[expect(
            unsafe_code,
            reason = "create Windows named auto-reset event for dt_shmem"
        )]
        let (h, err) = unsafe {
            let h = CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr());
            let err = GetLastError();
            (h, err)
        };
        if !h.is_null() {
            if err == ERROR_ALREADY_EXISTS {
                // SAFETY: closing colliding handle before retrying.
                #[expect(unsafe_code, reason = "close colliding event handle")]
                unsafe {
                    let _ = CloseHandle(h);
                }
                continue;
            }
            return Ok((h, candidate));
        }
    }
    Err(ShmemError::Io("CreateEventW failed".to_string()))
}

fn create_manual_shutdown_event() -> std::result::Result<HANDLE, ShmemError> {
    // SAFETY: unnamed manual-reset event initialized to nonsignaled.
    #[expect(unsafe_code, reason = "create Windows shutdown event for dt_shmem")]
    let h = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if h.is_null() {
        Err(ShmemError::Io("CreateEventW(shutdown) failed".to_string()))
    } else {
        Ok(h)
    }
}

pub(crate) struct ShmemTransport {
    pub(crate) name: String,
    mapping: usize,
    view: usize,
    mutex: usize,
    accept_event: usize,
    attach_event: usize,
    shutdown_event: usize,
}

// SAFETY: Windows kernel handles and shared memory mappings are process-wide and thread-safe.
#[expect(
    unsafe_code,
    reason = "Windows HANDLEs and mapped views are safe to share across threads"
)]
unsafe impl Send for ShmemTransport {}
// SAFETY: access to the mapped view is synchronized by the Windows named mutex and events.
#[expect(
    unsafe_code,
    reason = "Windows HANDLEs and mapped views are safe to share across threads"
)]
unsafe impl Sync for ShmemTransport {}

impl Drop for ShmemTransport {
    fn drop(&mut self) {
        // SAFETY: unmap view and close handles owned exclusively by `ShmemTransport`.
        #[expect(
            unsafe_code,
            reason = "cleanup Windows shared memory transport handles"
        )]
        unsafe {
            if self.view != 0 {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut std::ffi::c_void,
                });
            }
            for raw in [
                self.mapping,
                self.mutex,
                self.accept_event,
                self.attach_event,
                self.shutdown_event,
            ] {
                if raw != 0 {
                    let _ = CloseHandle(raw as HANDLE);
                }
            }
        }
    }
}

impl ShmemTransport {
    pub(crate) fn stop(&self) {
        if self.view != 0 {
            // SAFETY: `view` points to a valid mapped `SharedMemoryTransportLayout`.
            #[expect(unsafe_code, reason = "mark transport no longer listening")]
            unsafe {
                let layout = &mut *(self.view as *mut SharedMemoryTransportLayout);
                layout.is_listening = 0;
            }
        }
        if self.shutdown_event != 0 {
            // SAFETY: wake any thread waiting in `accept0`.
            #[expect(unsafe_code, reason = "signal transport shutdown event")]
            unsafe {
                let _ = SetEvent(self.shutdown_event as HANDLE);
            }
        }
    }
}

struct StreamHandles {
    ptr: usize,
    mutex: usize,
    has_data: usize,
    has_space: usize,
    state: AtomicU32,
}

pub(crate) struct ShmemConnection {
    mapping: usize,
    view: usize,
    other_process: usize,
    shutdown_event: usize,
    incoming: StreamHandles,
    outgoing: StreamHandles,
}

// SAFETY: Windows kernel handles and mapped views are process-wide and synchronized via Win32 mutexes.
#[expect(
    unsafe_code,
    reason = "Windows HANDLEs and mapped views are safe to share across threads"
)]
unsafe impl Send for ShmemConnection {}
// SAFETY: stream operations coordinate access through Win32 named mutexes and atomic state.
#[expect(
    unsafe_code,
    reason = "Windows HANDLEs and mapped views are safe to share across threads"
)]
unsafe impl Sync for ShmemConnection {}

impl Drop for ShmemConnection {
    fn drop(&mut self) {
        // SAFETY: release view and all Win32 kernel handles owned by `ShmemConnection`.
        #[expect(
            unsafe_code,
            reason = "cleanup Windows shared memory connection handles"
        )]
        unsafe {
            if self.view != 0 {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut std::ffi::c_void,
                });
            }
            for raw in [
                self.mapping,
                self.other_process,
                self.shutdown_event,
                self.incoming.mutex,
                self.incoming.has_data,
                self.incoming.has_space,
                self.outgoing.mutex,
                self.outgoing.has_data,
                self.outgoing.has_space,
            ] {
                if raw != 0 {
                    let _ = CloseHandle(raw as HANDLE);
                }
            }
        }
    }
}

impl ShmemConnection {
    pub(crate) fn close(&self) {
        self.incoming.state.store(STATE_CLOSED, Ordering::Release);
        self.outgoing.state.store(STATE_CLOSED, Ordering::Release);
        if self.shutdown_event != 0 {
            // SAFETY: wake any blocked send/receive wait immediately.
            #[expect(unsafe_code, reason = "signal connection shutdown event")]
            unsafe {
                let _ = SetEvent(self.shutdown_event as HANDLE);
            }
        }
    }

    fn wait_sync(&self, target: usize, timeout_ms: u32) -> std::result::Result<(), ShmemError> {
        let handles = [
            target as HANDLE,
            self.other_process as HANDLE,
            self.shutdown_event as HANDLE,
        ];
        let count = if self.other_process != 0 { 3 } else { 2 };
        let wait_arr = if self.other_process != 0 {
            handles
        } else {
            [
                target as HANDLE,
                self.shutdown_event as HANDLE,
                std::ptr::null_mut(),
            ]
        };
        // SAFETY: `wait_arr` contains `count` valid kernel handles.
        #[expect(unsafe_code, reason = "wait on dt_shmem synchronization handle")]
        let rc = unsafe { WaitForMultipleObjects(count, wait_arr.as_ptr(), 0, timeout_ms) };
        if rc == WAIT_OBJECT_0 || rc == WAIT_ABANDONED_0 {
            Ok(())
        } else if self.other_process != 0 && rc == WAIT_OBJECT_0 + 1 {
            Err(ShmemError::Io("Other process terminated".to_string()))
        } else if rc == WAIT_TIMEOUT {
            Err(ShmemError::Timeout("Timed out"))
        } else {
            Err(ShmemError::Io("stream closed".to_string()))
        }
    }

    pub(crate) fn receive_bytes(&self, dst: &mut [u8]) -> std::result::Result<(), ShmemError> {
        let stream = &self.incoming;
        if stream.state.load(Ordering::Acquire) != STATE_OPEN {
            return Err(ShmemError::Io("stream closed".to_string()));
        }
        let mut pos = 0usize;
        while pos < dst.len() {
            self.wait_sync(stream.mutex, INFINITE)?;
            // SAFETY: mutex is held; `stream.ptr` points to mapped `SharedStreamLayout`.
            #[expect(
                unsafe_code,
                reason = "read from shared memory ring buffer under mutex"
            )]
            let step = unsafe {
                if stream.state.load(Ordering::Acquire) != STATE_OPEN {
                    let _ = ReleaseMutex(stream.mutex as HANDLE);
                    return Err(ShmemError::Io("stream closed".to_string()));
                }
                let s = &mut *(stream.ptr as *mut SharedStreamLayout);
                if s.read_offset == s.write_offset && s.is_full == 0 {
                    let _ = ReleaseMutex(stream.mutex as HANDLE);
                    None
                } else {
                    let r = usize::try_from(s.read_offset).unwrap_or(0) % SHARED_BUFFER_SIZE;
                    let w = usize::try_from(s.write_offset).unwrap_or(0) % SHARED_BUFFER_SIZE;
                    let avail = if r < w { w - r } else { SHARED_BUFFER_SIZE - r };
                    let take = avail.min(dst.len() - pos);
                    if let (Some(dst_slice), Some(src_slice)) =
                        (dst.get_mut(pos..pos + take), s.buffer.get(r..r + take))
                    {
                        dst_slice.copy_from_slice(src_slice);
                    }
                    s.read_offset = i32::try_from((r + take) % SHARED_BUFFER_SIZE).unwrap_or(0);
                    s.is_full = 0;
                    let _ = SetEvent(stream.has_space as HANDLE);
                    let _ = ReleaseMutex(stream.mutex as HANDLE);
                    Some(take)
                }
            };
            match step {
                Some(n) => pos += n,
                None => self.wait_sync(stream.has_data, INFINITE)?,
            }
        }
        Ok(())
    }

    pub(crate) fn send_bytes(&self, src: &[u8]) -> std::result::Result<(), ShmemError> {
        let stream = &self.outgoing;
        if stream.state.load(Ordering::Acquire) != STATE_OPEN {
            return Err(ShmemError::Io("stream closed".to_string()));
        }
        let mut pos = 0usize;
        while pos < src.len() {
            self.wait_sync(stream.mutex, INFINITE)?;
            // SAFETY: mutex is held; `stream.ptr` points to mapped `SharedStreamLayout`.
            #[expect(unsafe_code, reason = "write to shared memory ring buffer under mutex")]
            let step = unsafe {
                if stream.state.load(Ordering::Acquire) != STATE_OPEN {
                    let _ = ReleaseMutex(stream.mutex as HANDLE);
                    return Err(ShmemError::Io("stream closed".to_string()));
                }
                let s = &mut *(stream.ptr as *mut SharedStreamLayout);
                if s.is_full != 0 {
                    let _ = ReleaseMutex(stream.mutex as HANDLE);
                    None
                } else {
                    let r = usize::try_from(s.read_offset).unwrap_or(0) % SHARED_BUFFER_SIZE;
                    let w = usize::try_from(s.write_offset).unwrap_or(0) % SHARED_BUFFER_SIZE;
                    let space = if w < r { r - w } else { SHARED_BUFFER_SIZE - w };
                    let put = space.min(src.len() - pos);
                    if let (Some(dst_slice), Some(src_slice)) =
                        (s.buffer.get_mut(w..w + put), src.get(pos..pos + put))
                    {
                        dst_slice.copy_from_slice(src_slice);
                    }
                    let next_w = (w + put) % SHARED_BUFFER_SIZE;
                    s.write_offset = i32::try_from(next_w).unwrap_or(0);
                    if next_w == r {
                        s.is_full = 1;
                    }
                    let _ = SetEvent(stream.has_data as HANDLE);
                    let _ = ReleaseMutex(stream.mutex as HANDLE);
                    Some(put)
                }
            };
            match step {
                Some(n) => pos += n,
                None => self.wait_sync(stream.has_space, INFINITE)?,
            }
        }
        Ok(())
    }

    /// Sends a big-endian Java JDWP packet in `dt_shmem` host-endian wire framing.
    pub(crate) fn send_packet(&self, pkt: &[u8]) -> std::result::Result<(), ShmemError> {
        let Some(head) = pkt.get(..11) else {
            return Err(ShmemError::Io("JDWP packet too short".to_string()));
        };
        let len_be = i32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let id_be = i32::from_be_bytes([head[4], head[5], head[6], head[7]]);
        let flags = head[8];
        let data_len = len_be - 11;
        let data_len_u = usize::try_from(data_len)
            .map_err(|_| ShmemError::Io("negative JDWP payload length".to_string()))?;
        let Some(payload) = pkt.get(11..11 + data_len_u) else {
            return Err(ShmemError::Io("JDWP packet truncated".to_string()));
        };

        let mut wire_hdr = [0u8; 11];
        wire_hdr[0..4].copy_from_slice(&id_be.to_ne_bytes());
        wire_hdr[4] = flags;
        if (flags & 0x80) != 0 {
            let err_be = u16::from_be_bytes([head[9], head[10]]);
            wire_hdr[5..7].copy_from_slice(&err_be.to_ne_bytes());
        } else {
            wire_hdr[5] = head[9];
            wire_hdr[6] = head[10];
        }
        wire_hdr[7..11].copy_from_slice(&data_len.to_ne_bytes());

        self.send_bytes(&wire_hdr)?;
        if !payload.is_empty() {
            self.send_bytes(payload)?;
        }
        Ok(())
    }

    /// Receives a `dt_shmem` host-endian JDWP packet and reconstructs big-endian Java `byte[]`.
    pub(crate) fn receive_packet(&self) -> std::result::Result<Vec<u8>, ShmemError> {
        let mut wire_hdr = [0u8; 11];
        self.receive_bytes(&mut wire_hdr)?;
        let id = i32::from_ne_bytes([wire_hdr[0], wire_hdr[1], wire_hdr[2], wire_hdr[3]]);
        let flags = wire_hdr[4];
        let data_len = i32::from_ne_bytes([wire_hdr[7], wire_hdr[8], wire_hdr[9], wire_hdr[10]]);
        let data_len_u = usize::try_from(data_len)
            .map_err(|_| ShmemError::Io("invalid negative JDWP data length".to_string()))?;
        let total_len = data_len
            .checked_add(11)
            .ok_or_else(|| ShmemError::Io("JDWP packet length overflow".to_string()))?;

        let mut out = vec![0u8; 11 + data_len_u];
        if let Some(hdr) = out.get_mut(..11) {
            hdr[0..4].copy_from_slice(&total_len.to_be_bytes());
            hdr[4..8].copy_from_slice(&id.to_be_bytes());
            hdr[8] = flags;
            if (flags & 0x80) != 0 {
                let err_code = u16::from_ne_bytes([wire_hdr[5], wire_hdr[6]]);
                hdr[9..11].copy_from_slice(&err_code.to_be_bytes());
            } else {
                hdr[9] = wire_hdr[5];
                hdr[10] = wire_hdr[6];
            }
        }
        if data_len_u > 0
            && let Some(body) = out.get_mut(11..)
        {
            self.receive_bytes(body)?;
        }
        Ok(out)
    }
}

/// Per-VM JDI Shared Memory Transport registry stored in `ResourceManager`.
pub(crate) struct SharedMemoryState {
    next_id: AtomicI64,
    pub(crate) transports: RwLock<HashMap<i64, Arc<ShmemTransport>>>,
    pub(crate) connections: RwLock<HashMap<i64, Arc<ShmemConnection>>>,
}

impl Default for SharedMemoryState {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            transports: RwLock::new(HashMap::new()),
            connections: RwLock::new(HashMap::new()),
        }
    }
}

impl SharedMemoryState {
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    pub(crate) fn alloc_id(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }
}

/// Starts listening on a new Windows shared-memory transport address.
pub(crate) fn start_listening(
    requested: Option<String>,
) -> std::result::Result<Arc<ShmemTransport>, ShmemError> {
    let explicit = requested.filter(|s| !s.is_empty());
    if let Some(ref name) = explicit
        && name.len() >= MAX_IPC_PREFIX
    {
        return Err(ShmemError::Io(
            "shared memory address is too long".to_string(),
        ));
    }

    let (mapping, name) = if let Some(name) = explicit {
        let wide = to_wide(&name);
        // SAFETY: creates a page-file backed shared memory mapping of size 0xf8.
        #[expect(
            unsafe_code,
            reason = "create Windows file mapping for dt_shmem listener"
        )]
        let (h, err) = unsafe {
            let h = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                u32::try_from(std::mem::size_of::<SharedMemoryTransportLayout>()).unwrap_or(0xf8),
                wide.as_ptr(),
            );
            (h, GetLastError())
        };
        if h.is_null() {
            return Err(ShmemError::Io("CreateFileMappingW failed".to_string()));
        }
        if err == ERROR_ALREADY_EXISTS {
            // SAFETY: close duplicate mapping handle.
            #[expect(unsafe_code, reason = "close duplicate file mapping handle")]
            unsafe {
                let _ = CloseHandle(h);
            }
            return Err(ShmemError::Io(format!("address already in use: {name}")));
        }
        (h, name)
    } else {
        let mut chosen = None;
        for idx in 0..=20u32 {
            let candidate = if idx == 0 {
                DEFAULT_ADDRESS.to_string()
            } else {
                format!("{DEFAULT_ADDRESS}.{idx}")
            };
            let wide = to_wide(&candidate);
            // SAFETY: creates a page-file backed shared memory mapping of size 0xf8.
            #[expect(
                unsafe_code,
                reason = "create auto-named Windows file mapping for dt_shmem"
            )]
            let (h, err) = unsafe {
                let h = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    u32::try_from(std::mem::size_of::<SharedMemoryTransportLayout>())
                        .unwrap_or(0xf8),
                    wide.as_ptr(),
                );
                (h, GetLastError())
            };
            if !h.is_null() {
                if err == ERROR_ALREADY_EXISTS {
                    // SAFETY: close colliding mapping handle and retry.
                    #[expect(unsafe_code, reason = "close colliding auto-named mapping handle")]
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    continue;
                }
                chosen = Some((h, candidate));
                break;
            }
        }
        chosen.ok_or_else(|| ShmemError::Io("CreateFileMappingW failed".to_string()))?
    };

    // SAFETY: `mapping` is a valid non-null mapping handle of size `SharedMemoryTransportLayout`.
    #[expect(
        unsafe_code,
        reason = "map SharedMemoryTransportLayout into process address space"
    )]
    let view_ptr = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 0).Value };
    if view_ptr.is_null() {
        // SAFETY: close mapping on failure.
        #[expect(unsafe_code, reason = "close file mapping after MapViewOfFile failure")]
        unsafe {
            let _ = CloseHandle(mapping);
        }
        return Err(ShmemError::Io("MapViewOfFile failed".to_string()));
    }

    let (mutex, mutex_name) = create_unique_mutex(&name)?;
    let (accept_event, accept_name) = create_unique_event(&name, "accept")?;
    let (attach_event, attach_name) = create_unique_event(&name, "attach")?;
    let shutdown_event = create_manual_shutdown_event()?;

    // SAFETY: `view_ptr` points to writable mapped memory of size `SharedMemoryTransportLayout`.
    #[expect(unsafe_code, reason = "initialize SharedMemoryTransportLayout fields")]
    unsafe {
        std::ptr::write_bytes(
            view_ptr.cast::<u8>(),
            0,
            std::mem::size_of::<SharedMemoryTransportLayout>(),
        );
        let layout = &mut *view_ptr.cast::<SharedMemoryTransportLayout>();
        write_c_name(&mut layout.mutex_name, &mutex_name);
        write_c_name(&mut layout.accept_event_name, &accept_name);
        write_c_name(&mut layout.attach_event_name, &attach_name);
        layout.accepting_pid = i64::from(GetCurrentProcessId());
        layout.is_listening = 1;
    }

    Ok(Arc::new(ShmemTransport {
        name,
        mapping: mapping as usize,
        view: view_ptr as usize,
        mutex: mutex as usize,
        accept_event: accept_event as usize,
        attach_event: attach_event as usize,
        shutdown_event: shutdown_event as usize,
    }))
}

fn init_stream_server(
    ptr: *mut SharedStreamLayout,
    base: &str,
) -> std::result::Result<StreamHandles, ShmemError> {
    let (mutex, mname) = create_unique_mutex(base)?;
    let (has_data, dname) = create_unique_event(base, "hasData")?;
    let (has_space, sname) = create_unique_event(base, "hasSpace")?;
    // SAFETY: `ptr` points inside a newly mapped `SharedMemoryLayout`.
    #[expect(
        unsafe_code,
        reason = "initialize server SharedStreamLayout synchronization names"
    )]
    unsafe {
        let s = &mut *ptr;
        write_c_name(&mut s.mutex_name, &mname);
        write_c_name(&mut s.has_data_event_name, &dname);
        write_c_name(&mut s.has_space_event_name, &sname);
        s.read_offset = 0;
        s.write_offset = 0;
        s.is_full = 0;
    }
    Ok(StreamHandles {
        ptr: ptr as usize,
        mutex: mutex as usize,
        has_data: has_data as usize,
        has_space: has_space as usize,
        state: AtomicU32::new(STATE_OPEN),
    })
}

fn open_stream_client(
    ptr: *mut SharedStreamLayout,
) -> std::result::Result<StreamHandles, ShmemError> {
    // SAFETY: `ptr` points inside a mapped `SharedMemoryLayout` initialized by server.
    #[expect(
        unsafe_code,
        reason = "read client SharedStreamLayout synchronization names"
    )]
    let (mname, dname, sname) = unsafe {
        let s = &*ptr;
        (
            read_c_name(&s.mutex_name),
            read_c_name(&s.has_data_event_name),
            read_c_name(&s.has_space_event_name),
        )
    };
    let mw = to_wide(&mname);
    let dw = to_wide(&dname);
    let sw = to_wide(&sname);
    // SAFETY: open named Win32 mutex and events created by the server process.
    #[expect(unsafe_code, reason = "open dt_shmem client synchronization handles")]
    let (mutex, has_data, has_space) = unsafe {
        (
            OpenMutexW(MUTEX_ALL_ACCESS, 0, mw.as_ptr()),
            OpenEventW(EVENT_ALL_ACCESS_MASK, 0, dw.as_ptr()),
            OpenEventW(EVENT_ALL_ACCESS_MASK, 0, sw.as_ptr()),
        )
    };
    if mutex.is_null() || has_data.is_null() || has_space.is_null() {
        // SAFETY: close any partially opened handles before returning error.
        #[expect(unsafe_code, reason = "cleanup partial dt_shmem client handles")]
        unsafe {
            for h in [mutex, has_data, has_space] {
                if !h.is_null() {
                    let _ = CloseHandle(h);
                }
            }
        }
        return Err(ShmemError::Io(
            "failed to open stream sync objects".to_string(),
        ));
    }
    Ok(StreamHandles {
        ptr: ptr as usize,
        mutex: mutex as usize,
        has_data: has_data as usize,
        has_space: has_space as usize,
        state: AtomicU32::new(STATE_OPEN),
    })
}

/// Accepts one incoming shared-memory connection on `transport`.
pub(crate) fn accept_connection(
    transport: &ShmemTransport,
    timeout: i64,
) -> std::result::Result<Arc<ShmemConnection>, ShmemError> {
    let wait_handles = [
        transport.attach_event as HANDLE,
        transport.shutdown_event as HANDLE,
    ];
    // SAFETY: `wait_handles` contains two valid Windows event handles.
    #[expect(unsafe_code, reason = "wait for client attach event in accept0")]
    let rc = unsafe { WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, timeout_to_ms(timeout)) };
    if rc == WAIT_TIMEOUT {
        return Err(ShmemError::Timeout(
            "Timed out waiting for target VM to connect",
        ));
    }
    if rc != WAIT_OBJECT_0 {
        return Err(ShmemError::Io("transport closed".to_string()));
    }

    // SAFETY: `transport.view` is mapped for the lifetime of `transport`.
    #[expect(unsafe_code, reason = "read attaching_pid from transport layout")]
    let attaching_pid = unsafe {
        let layout = &*(transport.view as *const SharedMemoryTransportLayout);
        layout.attaching_pid
    };
    let conn_name = format!("{}.{attaching_pid}", transport.name);
    let wide = to_wide(&conn_name);
    // SAFETY: creates shared memory region of size `SharedMemoryLayout` (0x28f0).
    #[expect(
        unsafe_code,
        reason = "create connection shared memory mapping in accept0"
    )]
    let mapping = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            u32::try_from(std::mem::size_of::<SharedMemoryLayout>()).unwrap_or(0x28f0),
            wide.as_ptr(),
        )
    };
    if mapping.is_null() {
        signal_accept(transport, false);
        return Err(ShmemError::Io(
            "CreateFileMappingW(connection) failed".to_string(),
        ));
    }
    // SAFETY: `mapping` is valid and non-null.
    #[expect(unsafe_code, reason = "map connection SharedMemoryLayout in accept0")]
    let view_ptr = unsafe { MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, 0).Value };
    if view_ptr.is_null() {
        // SAFETY: cleanup mapping on failure.
        #[expect(
            unsafe_code,
            reason = "close connection mapping on MapViewOfFile failure"
        )]
        unsafe {
            let _ = CloseHandle(mapping);
        }
        signal_accept(transport, false);
        return Err(ShmemError::Io(
            "MapViewOfFile(connection) failed".to_string(),
        ));
    }

    // SAFETY: `view_ptr` points to writable mapped `SharedMemoryLayout`.
    #[expect(unsafe_code, reason = "zero-initialize connection SharedMemoryLayout")]
    let (to_client_ptr, to_server_ptr) = unsafe {
        std::ptr::write_bytes(
            view_ptr.cast::<u8>(),
            0,
            std::mem::size_of::<SharedMemoryLayout>(),
        );
        let mem = view_ptr.cast::<SharedMemoryLayout>();
        (&raw mut (*mem).to_client, &raw mut (*mem).to_server)
    };

    let stoc_base = format!("{conn_name}.stoc");
    let ctos_base = format!("{conn_name}.ctos");
    let outgoing = init_stream_server(to_client_ptr, &stoc_base)?;
    let incoming = init_stream_server(to_server_ptr, &ctos_base)?;
    let shutdown_event = create_manual_shutdown_event()?;
    // SAFETY: open peer process with `SYNCHRONIZE` to detect peer termination.
    #[expect(
        unsafe_code,
        reason = "open attaching peer process handle for liveness monitoring"
    )]
    let other_process = unsafe {
        u32::try_from(attaching_pid)
            .ok()
            .map_or(std::ptr::null_mut(), |pid| OpenProcess(SYNCHRONIZE, 0, pid))
    };

    signal_accept(transport, true);
    Ok(Arc::new(ShmemConnection {
        mapping: mapping as usize,
        view: view_ptr as usize,
        other_process: other_process as usize,
        shutdown_event: shutdown_event as usize,
        incoming,
        outgoing,
    }))
}

fn signal_accept(transport: &ShmemTransport, accepted: bool) {
    // SAFETY: `transport.view` and `accept_event` are valid for `transport`'s lifetime.
    #[expect(unsafe_code, reason = "write is_accepted and signal accept_event")]
    unsafe {
        let layout = &mut *(transport.view as *mut SharedMemoryTransportLayout);
        layout.is_accepted = u8::from(accepted);
        let _ = SetEvent(transport.accept_event as HANDLE);
    }
}

/// Attaches to an existing listening shared-memory transport at `address`.
pub(crate) fn attach_connection(
    address: &str,
    timeout: i64,
) -> std::result::Result<Arc<ShmemConnection>, ShmemError> {
    if address.len() >= MAX_IPC_PREFIX {
        return Err(ShmemError::Io(
            "shared memory address is too long".to_string(),
        ));
    }
    let wide = to_wide(address);
    // SAFETY: opens existing transport shared memory mapping created by server.
    #[expect(unsafe_code, reason = "open existing dt_shmem transport mapping")]
    let t_mapping = unsafe { OpenFileMappingW(FILE_MAP_WRITE, 0, wide.as_ptr()) };
    if t_mapping.is_null() {
        return Err(ShmemError::Io(format!(
            "shmemBase_attach failed for {address}"
        )));
    }
    // SAFETY: `t_mapping` is a valid non-null mapping handle.
    #[expect(unsafe_code, reason = "map existing dt_shmem transport layout")]
    let t_view = unsafe { MapViewOfFile(t_mapping, FILE_MAP_WRITE, 0, 0, 0).Value };
    if t_view.is_null() {
        // SAFETY: close handle on error.
        #[expect(unsafe_code, reason = "close transport mapping handle on failure")]
        unsafe {
            let _ = CloseHandle(t_mapping);
        }
        return Err(ShmemError::Io(
            "MapViewOfFile(transport) failed".to_string(),
        ));
    }

    // SAFETY: `t_view` points to a mapped `SharedMemoryTransportLayout`.
    #[expect(unsafe_code, reason = "read transport sync object names")]
    let (mname, accept_name, attach_name) = unsafe {
        let layout = &*t_view.cast::<SharedMemoryTransportLayout>();
        (
            read_c_name(&layout.mutex_name),
            read_c_name(&layout.accept_event_name),
            read_c_name(&layout.attach_event_name),
        )
    };
    let mw = to_wide(&mname);
    let acw = to_wide(&accept_name);
    let atw = to_wide(&attach_name);
    // SAFETY: open transport mutex and handshake events.
    #[expect(
        unsafe_code,
        reason = "open transport handshake synchronization handles"
    )]
    let (t_mutex, t_accept, t_attach) = unsafe {
        (
            OpenMutexW(MUTEX_ALL_ACCESS, 0, mw.as_ptr()),
            OpenEventW(EVENT_ALL_ACCESS_MASK, 0, acw.as_ptr()),
            OpenEventW(EVENT_ALL_ACCESS_MASK, 0, atw.as_ptr()),
        )
    };

    let cleanup_transport = |release_mutex: bool| {
        // SAFETY: cleanup all temporary transport handles opened during attach handshake.
        #[expect(unsafe_code, reason = "cleanup transport handshake handles")]
        unsafe {
            if release_mutex && !t_mutex.is_null() {
                let _ = ReleaseMutex(t_mutex);
            }
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: t_view });
            for h in [t_mapping, t_mutex, t_accept, t_attach] {
                if !h.is_null() {
                    let _ = CloseHandle(h);
                }
            }
        }
    };

    if t_mutex.is_null() || t_accept.is_null() || t_attach.is_null() {
        cleanup_transport(false);
        return Err(ShmemError::Io(
            "failed to open transport sync objects".to_string(),
        ));
    }

    let ms = timeout_to_ms(timeout);
    // SAFETY: wait on transport mutex to serialize attach handshakes.
    #[expect(unsafe_code, reason = "lock transport handshake mutex")]
    let lock_rc = unsafe { WaitForMultipleObjects(1, &raw const t_mutex, 0, ms) };
    if lock_rc == WAIT_TIMEOUT {
        cleanup_transport(false);
        return Err(ShmemError::Timeout("Timed out waiting to attach"));
    }
    if lock_rc != WAIT_OBJECT_0 && lock_rc != WAIT_ABANDONED_0 {
        cleanup_transport(false);
        return Err(ShmemError::Io(
            "failed to acquire transport mutex".to_string(),
        ));
    }

    // SAFETY: transport mutex is held; write attaching PID and wake server.
    #[expect(unsafe_code, reason = "perform dt_shmem attach handshake under mutex")]
    let (self_pid, listening) = unsafe {
        let layout = &mut *t_view.cast::<SharedMemoryTransportLayout>();
        let listening = layout.is_listening != 0;
        let pid = GetCurrentProcessId();
        if listening {
            layout.attaching_pid = i64::from(pid);
            layout.is_accepted = 0;
            let _ = SetEvent(t_attach);
        }
        (pid, listening)
    };
    if !listening {
        cleanup_transport(true);
        return Err(ShmemError::Io("transport is not listening".to_string()));
    }

    // SAFETY: wait for server to signal `accept_event`.
    #[expect(unsafe_code, reason = "wait for server accept event")]
    let acc_rc = unsafe { WaitForMultipleObjects(1, &raw const t_accept, 0, ms) };
    if acc_rc == WAIT_TIMEOUT {
        cleanup_transport(true);
        return Err(ShmemError::Timeout("Timed out waiting to attach"));
    }
    if acc_rc != WAIT_OBJECT_0 {
        cleanup_transport(true);
        return Err(ShmemError::Io("attach handshake failed".to_string()));
    }

    // SAFETY: transport mutex is still held; read server acceptance and PID.
    #[expect(
        unsafe_code,
        reason = "read accept result and server PID from transport layout"
    )]
    let (accepted, accepting_pid) = unsafe {
        let layout = &*t_view.cast::<SharedMemoryTransportLayout>();
        (layout.is_accepted != 0, layout.accepting_pid)
    };
    cleanup_transport(true);

    if !accepted {
        return Err(ShmemError::Io(
            "connection refused by transport".to_string(),
        ));
    }

    let conn_name = format!("{address}.{self_pid}");
    let conn_wide = to_wide(&conn_name);
    // SAFETY: open connection mapping created by server during `accept0`.
    #[expect(unsafe_code, reason = "open connection shared memory mapping")]
    let c_mapping = unsafe { OpenFileMappingW(FILE_MAP_WRITE, 0, conn_wide.as_ptr()) };
    if c_mapping.is_null() {
        return Err(ShmemError::Io(
            "OpenFileMappingW(connection) failed".to_string(),
        ));
    }
    // SAFETY: `c_mapping` is valid and non-null.
    #[expect(unsafe_code, reason = "map connection SharedMemoryLayout")]
    let c_view = unsafe { MapViewOfFile(c_mapping, FILE_MAP_WRITE, 0, 0, 0).Value };
    if c_view.is_null() {
        // SAFETY: close handle on error.
        #[expect(
            unsafe_code,
            reason = "close connection mapping on MapViewOfFile failure"
        )]
        unsafe {
            let _ = CloseHandle(c_mapping);
        }
        return Err(ShmemError::Io(
            "MapViewOfFile(connection) failed".to_string(),
        ));
    }

    // SAFETY: `c_view` maps `SharedMemoryLayout`.
    #[expect(
        unsafe_code,
        reason = "obtain pointers to to_client and to_server streams"
    )]
    let (to_client_ptr, to_server_ptr) = unsafe {
        let mem = c_view.cast::<SharedMemoryLayout>();
        (&raw mut (*mem).to_client, &raw mut (*mem).to_server)
    };
    let incoming = open_stream_client(to_client_ptr)?;
    let outgoing = open_stream_client(to_server_ptr)?;
    let shutdown_event = create_manual_shutdown_event()?;
    // SAFETY: open server process with `SYNCHRONIZE` to detect peer death.
    #[expect(
        unsafe_code,
        reason = "open accepting peer process handle for liveness monitoring"
    )]
    let other_process = unsafe {
        u32::try_from(accepting_pid)
            .ok()
            .map_or(std::ptr::null_mut(), |pid| OpenProcess(SYNCHRONIZE, 0, pid))
    };

    Ok(Arc::new(ShmemConnection {
        mapping: c_mapping as usize,
        view: c_view as usize,
        other_process: other_process as usize,
        shutdown_event: shutdown_event as usize,
        incoming,
        outgoing,
    }))
}

pub(crate) fn pop_non_null_string(
    val: Option<ristretto_classloader::GcObject>,
    field: &str,
) -> Result<String> {
    let Some(obj) = val else {
        return Err(NullPointerException(Some(format!("{field} is null"))).into());
    };
    Ok(obj.as_object_view()?.as_string()?)
}
