//! Cross-platform PC/SC dynamic library backend for `sun.security.smartcardio`.
//!
//! Dynamically binds to the host PC/SC library (`PCSC.framework` on macOS, `libpcsclite.so.1` on
//! Linux/Unix, `winscard.dll` on Windows) with exact platform ABI struct layouts and calling
//! conventions.

use ristretto_classloader::Value;
use ristretto_types::{Error, Result, Thread, VM};
#[cfg(not(target_family = "wasm"))]
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
#[cfg(not(target_family = "wasm"))]
use std::ptr;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::{Mutex, RwLock};

/// PC/SC status code: the Smart Card resource manager is not running (`0x8010001D`).
pub const SCARD_E_NO_SERVICE: i32 = 0x8010_001Du32.cast_signed();

/// PC/SC status code: buffer too small (`0x80100008`).
#[cfg(not(target_family = "wasm"))]
const SCARD_E_INSUFFICIENT_BUFFER: i32 = 0x8010_0008u32.cast_signed();

/// PC/SC status code: unknown reader (`0x80100009`).
#[cfg(not(target_family = "wasm"))]
pub const SCARD_E_UNKNOWN_READER: i32 = 0x8010_0009u32.cast_signed();

/// Maximum APDU / control receive buffer size matching `OpenJDK`'s `MAX_STACK_BUFFER_SIZE`.
#[cfg(not(target_family = "wasm"))]
pub const MAX_BUFFER_SIZE: usize = 8192;

// ============================================================================
// Platform-specific PC/SC C ABI types and struct layouts
// ============================================================================

#[cfg(target_os = "macos")]
pub type PcscDword = u32;
#[cfg(target_os = "macos")]
pub type PcscLong = i32;
#[cfg(target_os = "macos")]
pub type PcscContext = i32;
#[cfg(target_os = "macos")]
pub type PcscHandle = i32;

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
pub type PcscDword = libc::c_ulong;
#[cfg(all(target_family = "unix", not(target_os = "macos")))]
pub type PcscLong = libc::c_long;
#[cfg(all(target_family = "unix", not(target_os = "macos")))]
pub type PcscContext = libc::c_long;
#[cfg(all(target_family = "unix", not(target_os = "macos")))]
pub type PcscHandle = libc::c_long;

#[cfg(target_family = "windows")]
pub type PcscDword = u32;
#[cfg(target_family = "windows")]
pub type PcscLong = i32;
#[cfg(target_family = "windows")]
pub type PcscContext = usize;
#[cfg(target_family = "windows")]
pub type PcscHandle = usize;

/// `SCARD_IO_REQUEST` on macOS (`#pragma pack(1)`).
#[cfg(target_os = "macos")]
#[repr(C, packed(1))]
#[derive(Clone, Copy, Debug)]
pub struct ScardIoRequest {
    pub dw_protocol: PcscDword,
    pub cb_pci_length: PcscDword,
}

/// `SCARD_IO_REQUEST` on non-macOS Unix and Windows (natural alignment).
#[cfg(all(not(target_family = "wasm"), not(target_os = "macos")))]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ScardIoRequest {
    pub dw_protocol: PcscDword,
    pub cb_pci_length: PcscDword,
}

/// `SCARD_READERSTATE` on macOS (`#pragma pack(1)`, `MAX_ATR_SIZE = 33`, `size = 61` on 64-bit).
#[cfg(target_os = "macos")]
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct ScardReaderState {
    pub sz_reader: *const c_char,
    pub pv_user_data: *mut c_void,
    pub dw_current_state: PcscDword,
    pub dw_event_state: PcscDword,
    pub cb_atr: PcscDword,
    pub rgb_atr: [u8; 33],
}

/// `SCARD_READERSTATE` on Linux/non-macOS Unix (natural alignment, `MAX_ATR_SIZE = 33`, `size = 80` on LP64).
#[cfg(all(target_family = "unix", not(target_os = "macos")))]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ScardReaderState {
    pub sz_reader: *const c_char,
    pub pv_user_data: *mut c_void,
    pub dw_current_state: PcscDword,
    pub dw_event_state: PcscDword,
    pub cb_atr: PcscDword,
    pub rgb_atr: [u8; 33],
}

/// `SCARD_READERSTATEA` on Windows (natural alignment, `rgbAtr` is 36 bytes, `size = 64` on x64).
#[cfg(target_family = "windows")]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ScardReaderState {
    pub sz_reader: *const c_char,
    pub pv_user_data: *mut c_void,
    pub dw_current_state: PcscDword,
    pub dw_event_state: PcscDword,
    pub cb_atr: PcscDword,
    pub rgb_atr: [u8; 36],
}

// ============================================================================
// Function pointer types
// ============================================================================

#[cfg(target_family = "unix")]
type FnEstablishContext =
    unsafe extern "C" fn(PcscDword, *const c_void, *const c_void, *mut PcscContext) -> PcscLong;
#[cfg(target_family = "unix")]
type FnReleaseContext = unsafe extern "C" fn(PcscContext) -> PcscLong;
#[cfg(target_family = "unix")]
type FnListReaders =
    unsafe extern "C" fn(PcscContext, *const c_char, *mut c_char, *mut PcscDword) -> PcscLong;
#[cfg(target_family = "unix")]
type FnConnect = unsafe extern "C" fn(
    PcscContext,
    *const c_char,
    PcscDword,
    PcscDword,
    *mut PcscHandle,
    *mut PcscDword,
) -> PcscLong;
#[cfg(target_family = "unix")]
type FnDisconnect = unsafe extern "C" fn(PcscHandle, PcscDword) -> PcscLong;
#[cfg(target_family = "unix")]
type FnStatus = unsafe extern "C" fn(
    PcscHandle,
    *mut c_char,
    *mut PcscDword,
    *mut PcscDword,
    *mut PcscDword,
    *mut u8,
    *mut PcscDword,
) -> PcscLong;
#[cfg(target_family = "unix")]
type FnGetStatusChange =
    unsafe extern "C" fn(PcscContext, PcscDword, *mut ScardReaderState, PcscDword) -> PcscLong;
#[cfg(target_family = "unix")]
type FnTransmit = unsafe extern "C" fn(
    PcscHandle,
    *const ScardIoRequest,
    *const u8,
    PcscDword,
    *mut ScardIoRequest,
    *mut u8,
    *mut PcscDword,
) -> PcscLong;
#[cfg(target_family = "unix")]
type FnBeginTransaction = unsafe extern "C" fn(PcscHandle) -> PcscLong;
#[cfg(target_family = "unix")]
type FnEndTransaction = unsafe extern "C" fn(PcscHandle, PcscDword) -> PcscLong;
#[cfg(target_family = "unix")]
type FnControl = unsafe extern "C" fn(
    PcscHandle,
    PcscDword,
    *const c_void,
    PcscDword,
    *mut c_void,
    PcscDword,
    *mut PcscDword,
) -> PcscLong;

#[cfg(target_family = "windows")]
type FnEstablishContext = unsafe extern "system" fn(
    PcscDword,
    *const c_void,
    *const c_void,
    *mut PcscContext,
) -> PcscLong;
#[cfg(target_family = "windows")]
type FnReleaseContext = unsafe extern "system" fn(PcscContext) -> PcscLong;
#[cfg(target_family = "windows")]
type FnListReaders =
    unsafe extern "system" fn(PcscContext, *const c_char, *mut c_char, *mut PcscDword) -> PcscLong;
#[cfg(target_family = "windows")]
type FnConnect = unsafe extern "system" fn(
    PcscContext,
    *const c_char,
    PcscDword,
    PcscDword,
    *mut PcscHandle,
    *mut PcscDword,
) -> PcscLong;
#[cfg(target_family = "windows")]
type FnDisconnect = unsafe extern "system" fn(PcscHandle, PcscDword) -> PcscLong;
#[cfg(target_family = "windows")]
type FnStatus = unsafe extern "system" fn(
    PcscHandle,
    *mut c_char,
    *mut PcscDword,
    *mut PcscDword,
    *mut PcscDword,
    *mut u8,
    *mut PcscDword,
) -> PcscLong;
#[cfg(target_family = "windows")]
type FnGetStatusChange =
    unsafe extern "system" fn(PcscContext, PcscDword, *mut ScardReaderState, PcscDword) -> PcscLong;
#[cfg(target_family = "windows")]
type FnTransmit = unsafe extern "system" fn(
    PcscHandle,
    *const ScardIoRequest,
    *const u8,
    PcscDword,
    *mut ScardIoRequest,
    *mut u8,
    *mut PcscDword,
) -> PcscLong;
#[cfg(target_family = "windows")]
type FnBeginTransaction = unsafe extern "system" fn(PcscHandle) -> PcscLong;
#[cfg(target_family = "windows")]
type FnEndTransaction = unsafe extern "system" fn(PcscHandle, PcscDword) -> PcscLong;
#[cfg(target_family = "windows")]
type FnControl = unsafe extern "system" fn(
    PcscHandle,
    PcscDword,
    *const c_void,
    PcscDword,
    *mut c_void,
    PcscDword,
    *mut PcscDword,
) -> PcscLong;

/// Loaded native PC/SC library and resolved function pointers.
#[cfg(not(target_family = "wasm"))]
pub struct PcscLibrary {
    _library: libloading::Library,
    establish_context: FnEstablishContext,
    release_context: Option<FnReleaseContext>,
    list_readers: FnListReaders,
    connect: FnConnect,
    disconnect: FnDisconnect,
    status: FnStatus,
    get_status_change: FnGetStatusChange,
    transmit: FnTransmit,
    begin_transaction: FnBeginTransaction,
    end_transaction: FnEndTransaction,
    control: FnControl,
}

#[cfg(not(target_family = "wasm"))]
impl fmt::Debug for PcscLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcscLibrary").finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
impl PcscLibrary {
    #[expect(
        unsafe_code,
        reason = "resolve typed PC/SC function pointer from dynamically loaded shared library"
    )]
    fn resolve<T: Copy>(lib: &libloading::Library, name: &str) -> Result<T> {
        let mut sym_name = Vec::with_capacity(name.len() + 1);
        sym_name.extend_from_slice(name.as_bytes());
        sym_name.push(0);
        // SAFETY: `lib` remains alive for the lifetime of `PcscLibrary`; symbol signatures match
        // the platform's PC/SC header definitions.
        let sym = unsafe { lib.get::<T>(sym_name.as_slice()) }.map_err(|_| {
            ristretto_types::JavaError::NullPointerException(Some(format!(
                "Symbol not found: {name}"
            )))
        })?;
        Ok(*sym)
    }

    #[expect(
        unsafe_code,
        reason = "resolve optional SCardReleaseContext cleanup symbol from PC/SC library"
    )]
    fn resolve_opt<T: Copy>(lib: &libloading::Library, name: &str) -> Option<T> {
        let mut sym_name = Vec::with_capacity(name.len() + 1);
        sym_name.extend_from_slice(name.as_bytes());
        sym_name.push(0);
        // SAFETY: `lib` remains alive for the lifetime of `PcscLibrary`.
        unsafe { lib.get::<T>(sym_name.as_slice()) }
            .ok()
            .map(|s| *s)
    }

    /// Loads the PC/SC shared library from `path` (`RTLD_LAZY` on Unix, standard loader on Windows).
    ///
    /// # Errors
    /// Returns `IOException` if the library cannot be opened, or `NullPointerException` if a
    /// required PC/SC symbol is missing.
    pub fn load(path: &str) -> Result<Self> {
        #[cfg(target_family = "unix")]
        let lib = {
            #[expect(unsafe_code, reason = "dlopen PC/SC library with RTLD_LAZY")]
            // SAFETY: `libloading::os::unix::Library::open` safely wraps `dlopen(path, RTLD_LAZY)`.
            let unix_lib = unsafe {
                libloading::os::unix::Library::open(Some(path), libloading::os::unix::RTLD_LAZY)
            }
            .map_err(|e| ristretto_types::JavaError::IoException(e.to_string()))?;
            libloading::Library::from(unix_lib)
        };
        #[cfg(target_family = "windows")]
        let lib = {
            #[expect(unsafe_code, reason = "LoadLibraryW for winscard.dll")]
            // SAFETY: `libloading::Library::new` safely wraps `LoadLibraryW`.
            unsafe { libloading::Library::new(path) }
                .map_err(|e| ristretto_types::JavaError::IoException(e.to_string()))?
        };

        #[cfg(target_family = "windows")]
        let (list_sym, connect_sym, status_sym, change_sym) = (
            "SCardListReadersA",
            "SCardConnectA",
            "SCardStatusA",
            "SCardGetStatusChangeA",
        );
        #[cfg(target_family = "unix")]
        let (list_sym, connect_sym, status_sym, change_sym) = (
            "SCardListReaders",
            "SCardConnect",
            "SCardStatus",
            "SCardGetStatusChange",
        );

        let establish_context = Self::resolve(&lib, "SCardEstablishContext")?;
        let release_context = Self::resolve_opt(&lib, "SCardReleaseContext");
        let list_readers = Self::resolve(&lib, list_sym)?;
        let connect = Self::resolve(&lib, connect_sym)?;
        let disconnect = Self::resolve(&lib, "SCardDisconnect")?;
        let status = Self::resolve(&lib, status_sym)?;
        let get_status_change = Self::resolve(&lib, change_sym)?;
        let transmit = Self::resolve(&lib, "SCardTransmit")?;
        let begin_transaction = Self::resolve(&lib, "SCardBeginTransaction")?;
        let end_transaction = Self::resolve(&lib, "SCardEndTransaction")?;

        #[cfg(target_os = "macos")]
        let control = Self::resolve(&lib, "SCardControl132")?;
        #[cfg(all(target_family = "unix", not(target_os = "macos")))]
        let control = Self::resolve(&lib, "SCardControl")
            .or_else(|_| Self::resolve(&lib, "SCardControl132"))?;
        #[cfg(target_family = "windows")]
        let control = Self::resolve(&lib, "SCardControl")?;

        Ok(Self {
            _library: lib,
            establish_context,
            release_context,
            list_readers,
            connect,
            disconnect,
            status,
            get_status_change,
            transmit,
            begin_transaction,
            end_transaction,
            control,
        })
    }

    pub fn establish_context(&self, scope: i32) -> std::result::Result<PcscContext, i32> {
        let mut ctx: PcscContext = 0;
        #[expect(unsafe_code, reason = "FFI call to SCardEstablishContext")]
        // SAFETY: `ctx` is a valid aligned out-pointer; reserved pointers are null per spec.
        let rv = unsafe {
            (self.establish_context)(
                dword_from_i32(scope),
                ptr::null(),
                ptr::null(),
                &raw mut ctx,
            )
        };
        check_rv(rv).map(|()| ctx)
    }

    pub fn release_context(&self, ctx: PcscContext) {
        if let Some(release) = self.release_context {
            #[expect(unsafe_code, reason = "FFI call to SCardReleaseContext on VM drop")]
            // SAFETY: `ctx` was returned by `SCardEstablishContext` on this same library handle.
            let _ = unsafe { release(ctx) };
        }
    }

    pub fn list_readers(&self, ctx: PcscContext) -> std::result::Result<Option<Vec<String>>, i32> {
        let mut size: PcscDword = 0;
        #[expect(unsafe_code, reason = "query reader list length via SCardListReaders")]
        // SAFETY: passing null buffer queries the required length into `size`.
        let rv = unsafe { (self.list_readers)(ctx, ptr::null(), ptr::null_mut(), &raw mut size) };
        check_rv(rv)?;
        let len = usize::try_from(size).unwrap_or(0);
        if len == 0 {
            return Ok(None);
        }
        let mut buf = vec![0u8; len];
        #[expect(unsafe_code, reason = "read reader multi-string via SCardListReaders")]
        // SAFETY: `buf` is writable for `size` bytes.
        let rv = unsafe {
            (self.list_readers)(ctx, ptr::null(), buf.as_mut_ptr().cast(), &raw mut size)
        };
        check_rv(rv)?;
        let actual_len = usize::try_from(size).unwrap_or(0).min(buf.len());
        Ok(Some(parse_multi_string(
            buf.get(..actual_len).unwrap_or(&[]),
        )))
    }

    pub fn connect(
        &self,
        ctx: PcscContext,
        reader: &CStr,
        share_mode: i32,
        preferred_protocols: i32,
    ) -> std::result::Result<PcscHandle, i32> {
        let mut card: PcscHandle = 0;
        let mut active_protocol: PcscDword = 0;
        #[expect(unsafe_code, reason = "FFI call to SCardConnect")]
        // SAFETY: `reader` is NUL-terminated; `card` and `active_protocol` are valid out-pointers.
        let rv = unsafe {
            (self.connect)(
                ctx,
                reader.as_ptr(),
                dword_from_i32(share_mode),
                dword_from_i32(preferred_protocols),
                &raw mut card,
                &raw mut active_protocol,
            )
        };
        check_rv(rv).map(|()| card)
    }

    pub fn disconnect(&self, card: PcscHandle, disposition: i32) -> std::result::Result<(), i32> {
        #[expect(unsafe_code, reason = "FFI call to SCardDisconnect")]
        // SAFETY: `card` handle validity is checked by the PC/SC service.
        let rv = unsafe { (self.disconnect)(card, dword_from_i32(disposition)) };
        check_rv(rv)
    }

    pub fn status(&self, card: PcscHandle) -> std::result::Result<(u8, u8, Vec<u8>), i32> {
        let mut reader_buf = vec![0u8; 256];
        let mut reader_len = dword_from_usize(reader_buf.len());
        let mut state: PcscDword = 0;
        let mut protocol: PcscDword = 0;
        let mut atr_buf = vec![0u8; 128];
        let mut atr_len = dword_from_usize(atr_buf.len());

        #[expect(unsafe_code, reason = "FFI call to SCardStatus")]
        // SAFETY: all buffers and length pointers are valid for their declared capacities.
        let mut rv = unsafe {
            (self.status)(
                card,
                reader_buf.as_mut_ptr().cast(),
                &raw mut reader_len,
                &raw mut state,
                &raw mut protocol,
                atr_buf.as_mut_ptr(),
                &raw mut atr_len,
            )
        };

        if rv != 0 && rv_to_i32(rv) == SCARD_E_INSUFFICIENT_BUFFER {
            let need_reader = usize::try_from(reader_len).unwrap_or(256).clamp(256, 4096);
            let need_atr = usize::try_from(atr_len).unwrap_or(128).clamp(128, 4096);
            reader_buf.resize(need_reader, 0);
            atr_buf.resize(need_atr, 0);
            reader_len = dword_from_usize(reader_buf.len());
            atr_len = dword_from_usize(atr_buf.len());
            #[expect(unsafe_code, reason = "retry SCardStatus with resized buffers")]
            {
                // SAFETY: resized buffers match `reader_len` and `atr_len`.
                rv = unsafe {
                    (self.status)(
                        card,
                        reader_buf.as_mut_ptr().cast(),
                        &raw mut reader_len,
                        &raw mut state,
                        &raw mut protocol,
                        atr_buf.as_mut_ptr(),
                        &raw mut atr_len,
                    )
                };
            }
        }
        check_rv(rv)?;
        let actual_atr = usize::try_from(atr_len).unwrap_or(0).min(atr_buf.len());
        atr_buf.truncate(actual_atr);
        let state_byte = u8::try_from(state & 0xFF).unwrap_or(0);
        let proto_byte = u8::try_from(protocol & 0xFF).unwrap_or(0);
        Ok((state_byte, proto_byte, atr_buf))
    }

    pub fn get_status_change(
        &self,
        ctx: PcscContext,
        timeout_ms: i64,
        current_states: &[i32],
        reader_names: &[CString],
    ) -> std::result::Result<Vec<i32>, i32> {
        let mut states: Vec<ScardReaderState> = reader_names
            .iter()
            .zip(current_states.iter())
            .map(|(name, &cur)| ScardReaderState {
                sz_reader: name.as_ptr(),
                pv_user_data: ptr::null_mut(),
                dw_current_state: dword_from_i32(cur),
                dw_event_state: 0,
                cb_atr: 0,
                #[cfg(target_family = "windows")]
                rgb_atr: [0u8; 36],
                #[cfg(not(target_family = "windows"))]
                rgb_atr: [0u8; 33],
            })
            .collect();

        let timeout = convert_timeout(timeout_ms);
        let count = dword_from_usize(states.len());
        #[expect(unsafe_code, reason = "FFI call to SCardGetStatusChange")]
        // SAFETY: `reader_names` outlives `states` across the call; `states` has `count` items.
        let rv = unsafe { (self.get_status_change)(ctx, timeout, states.as_mut_ptr(), count) };
        check_rv(rv)?;

        let result = states
            .iter()
            .map(|s| {
                // Read by value to remain sound on packed(1) macOS structs.
                let ev = s.dw_event_state;
                dword_to_i32(ev)
            })
            .collect();
        Ok(result)
    }

    pub fn transmit(
        &self,
        card: PcscHandle,
        protocol: i32,
        send_buf: &[u8],
    ) -> std::result::Result<Vec<u8>, i32> {
        let send_pci = ScardIoRequest {
            dw_protocol: dword_from_i32(protocol),
            cb_pci_length: dword_from_usize(size_of::<ScardIoRequest>()),
        };
        let mut recv_buf = vec![0u8; MAX_BUFFER_SIZE];
        let mut recv_len = dword_from_usize(recv_buf.len());
        let send_ptr = if send_buf.is_empty() {
            ptr::null()
        } else {
            send_buf.as_ptr()
        };
        #[expect(unsafe_code, reason = "FFI call to SCardTransmit")]
        // SAFETY: `send_pci`, `send_buf`, and `recv_buf` are valid for the duration of the call.
        let rv = unsafe {
            (self.transmit)(
                card,
                &raw const send_pci,
                send_ptr,
                dword_from_usize(send_buf.len()),
                ptr::null_mut(),
                recv_buf.as_mut_ptr(),
                &raw mut recv_len,
            )
        };
        check_rv(rv)?;
        let actual = usize::try_from(recv_len).unwrap_or(0).min(recv_buf.len());
        recv_buf.truncate(actual);
        Ok(recv_buf)
    }

    pub fn begin_transaction(&self, card: PcscHandle) -> std::result::Result<(), i32> {
        #[expect(unsafe_code, reason = "FFI call to SCardBeginTransaction")]
        // SAFETY: `card` handle validity is checked by the PC/SC service.
        let rv = unsafe { (self.begin_transaction)(card) };
        check_rv(rv)
    }

    pub fn end_transaction(
        &self,
        card: PcscHandle,
        disposition: i32,
    ) -> std::result::Result<(), i32> {
        #[expect(unsafe_code, reason = "FFI call to SCardEndTransaction")]
        // SAFETY: `card` handle validity is checked by the PC/SC service.
        let rv = unsafe { (self.end_transaction)(card, dword_from_i32(disposition)) };
        check_rv(rv)
    }

    pub fn control(
        &self,
        card: PcscHandle,
        control_code: i32,
        send_buf: &[u8],
    ) -> std::result::Result<Vec<u8>, i32> {
        let mut recv_buf = vec![0u8; MAX_BUFFER_SIZE];
        let mut bytes_returned: PcscDword = 0;
        let send_ptr = if send_buf.is_empty() {
            ptr::null()
        } else {
            send_buf.as_ptr().cast()
        };
        #[expect(unsafe_code, reason = "FFI call to SCardControl / SCardControl132")]
        // SAFETY: `send_buf` and `recv_buf` are valid for their specified byte lengths.
        let rv = unsafe {
            (self.control)(
                card,
                dword_from_i32(control_code),
                send_ptr,
                dword_from_usize(send_buf.len()),
                recv_buf.as_mut_ptr().cast(),
                dword_from_usize(recv_buf.len()),
                &raw mut bytes_returned,
            )
        };
        check_rv(rv)?;
        let actual = usize::try_from(bytes_returned)
            .unwrap_or(0)
            .min(recv_buf.len());
        recv_buf.truncate(actual);
        Ok(recv_buf)
    }
}

/// Per-VM PC/SC state stored in `vm.resource_manager()`.
#[derive(Default)]
pub struct PcscState {
    #[cfg(not(target_family = "wasm"))]
    library: RwLock<Option<Arc<PcscLibrary>>>,
    #[cfg(not(target_family = "wasm"))]
    contexts: Mutex<Vec<PcscContext>>,
}

impl fmt::Debug for PcscState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PcscState").finish_non_exhaustive()
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for PcscState {
    fn drop(&mut self) {
        let lib = self
            .library
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(lib) = lib {
            let mut contexts = self
                .contexts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for ctx in contexts.drain(..) {
                lib.release_context(ctx);
            }
        }
    }
}

impl PcscState {
    /// Retrieves or lazily initializes the VM-scoped `PcscState`.
    ///
    /// # Errors
    /// Returns an error if the VM resource manager fails.
    pub fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Loads and installs a PC/SC library handle on Unix (`PlatformPCSC.initialize`).
    ///
    /// # Errors
    /// Returns `IOException` on open failure or `NullPointerException` on missing symbols.
    #[cfg(target_family = "unix")]
    pub fn initialize(&self, path: &str) -> Result<()> {
        let loaded = Arc::new(PcscLibrary::load(path)?);
        *self
            .library
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(loaded);
        Ok(())
    }

    /// Returns the loaded `PcscLibrary` (lazily loading `winscard.dll` on Windows).
    #[cfg(not(target_family = "wasm"))]
    pub fn library(&self) -> std::result::Result<Arc<PcscLibrary>, i32> {
        let existing = self
            .library
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(lib) = existing {
            return Ok(lib);
        }
        #[cfg(target_family = "windows")]
        {
            let loaded =
                Arc::new(PcscLibrary::load("winscard.dll").map_err(|_| SCARD_E_NO_SERVICE)?);
            *self
                .library
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&loaded));
            Ok(loaded)
        }
        #[cfg(not(target_family = "windows"))]
        Err(SCARD_E_NO_SERVICE)
    }

    /// Tracks an established PC/SC context for automatic release on VM shutdown.
    #[cfg(not(target_family = "wasm"))]
    pub fn track_context(&self, ctx: PcscContext) {
        self.contexts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ctx);
    }
}

/// Converts a Java signed `i32` bitmask into `PcscDword` without sign-extension on LP64.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn dword_from_i32(value: i32) -> PcscDword {
    PcscDword::from(value.cast_unsigned())
}

/// Converts a `PcscDword` bitmask into a Java signed `i32` (preserving low 32 bits).
#[cfg(not(target_family = "wasm"))]
#[must_use]
fn dword_to_i32(value: PcscDword) -> i32 {
    #[cfg(any(target_os = "macos", target_family = "windows"))]
    {
        value.cast_signed()
    }
    #[cfg(not(any(target_os = "macos", target_family = "windows")))]
    {
        u32::try_from(value & PcscDword::from(u32::MAX))
            .unwrap_or(0)
            .cast_signed()
    }
}

/// Converts a `usize` buffer length into `PcscDword`.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn dword_from_usize(value: usize) -> PcscDword {
    PcscDword::try_from(value).unwrap_or(PcscDword::MAX)
}

/// Converts a PC/SC `LONG` return code to `i32` (preserving low 32 bits on Linux LP64).
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn rv_to_i32(rv: PcscLong) -> i32 {
    #[cfg(any(target_os = "macos", target_family = "windows"))]
    {
        rv
    }
    #[cfg(not(any(target_os = "macos", target_family = "windows")))]
    {
        #[expect(clippy::cast_possible_truncation)]
        {
            rv as i32
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn check_rv(rv: PcscLong) -> std::result::Result<(), i32> {
    if rv == 0 { Ok(()) } else { Err(rv_to_i32(rv)) }
}

/// Converts a Java `SCardGetStatusChange` millisecond timeout (`-1` = `INFINITE`) into `PcscDword`.
#[cfg(not(target_family = "wasm"))]
#[must_use]
pub fn convert_timeout(timeout_ms: i64) -> PcscDword {
    let raw: u32 = if timeout_ms < 0 {
        u32::MAX
    } else {
        u32::try_from(timeout_ms).unwrap_or(u32::MAX - 1)
    };
    PcscDword::from(raw)
}

/// Parses a PC/SC double-NUL-terminated multi-string buffer into a list of reader names.
#[must_use]
pub fn parse_multi_string(bytes: &[u8]) -> Vec<String> {
    let mut readers = Vec::new();
    let mut start = 0usize;
    while start < bytes.len() {
        let rest = bytes.get(start..).unwrap_or(&[]);
        let nul_rel = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        if nul_rel == 0 {
            break;
        }
        if let Some(slice) = rest.get(..nul_rel) {
            readers.push(String::from_utf8_lossy(slice).into_owned());
        }
        start = start.saturating_add(nul_rel).saturating_add(1);
    }
    readers
}

/// Constructs and returns `Error::Throwable(new sun.security.smartcardio.PCSCException(code))`.
pub async fn pcsc_exception<T: Thread>(thread: &T, code: i32) -> Error {
    match thread
        .object(
            "sun/security/smartcardio/PCSCException",
            "I",
            &[Value::Int(code)],
        )
        .await
    {
        Ok(throwable) => Error::Throwable(throwable),
        Err(error) => error,
    }
}

#[cfg(all(test, target_family = "unix"))]
impl PcscLibrary {
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn from_test_fns(
        establish_context: FnEstablishContext,
        release_context: Option<FnReleaseContext>,
        list_readers: FnListReaders,
        connect: FnConnect,
        disconnect: FnDisconnect,
        status: FnStatus,
        get_status_change: FnGetStatusChange,
        transmit: FnTransmit,
        begin_transaction: FnBeginTransaction,
        end_transaction: FnEndTransaction,
        control: FnControl,
    ) -> Self {
        let library = libloading::Library::from(libloading::os::unix::Library::this());
        Self {
            _library: library,
            establish_context,
            release_context,
            list_readers,
            connect,
            disconnect,
            status,
            get_status_change,
            transmit,
            begin_transaction,
            end_transaction,
            control,
        }
    }
}

#[cfg(all(test, target_family = "unix"))]
impl PcscState {
    pub(crate) fn install_test_library(&self, library: Arc<PcscLibrary>) {
        *self
            .library
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(library);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_multi_string() {
        assert_eq!(parse_multi_string(b""), Vec::<String>::new());
        assert_eq!(parse_multi_string(b"\0"), Vec::<String>::new());
        assert_eq!(parse_multi_string(b"\0\0"), Vec::<String>::new());
        assert_eq!(parse_multi_string(b"Reader 1\0\0"), vec!["Reader 1"]);
        assert_eq!(
            parse_multi_string(b"Reader A\0Reader B\0\0"),
            vec!["Reader A", "Reader B"]
        );
        assert_eq!(parse_multi_string(b"Truncated"), vec!["Truncated"]);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_convert_timeout_and_rv() {
        assert_eq!(convert_timeout(-1), PcscDword::from(u32::MAX));
        assert_eq!(convert_timeout(0), PcscDword::from(0u32));
        assert_eq!(convert_timeout(250), PcscDword::from(250u32));
        assert_eq!(convert_timeout(i64::MAX), PcscDword::from(u32::MAX - 1));
        let no_readers = 0x8010_002Eu32.cast_signed();
        assert_eq!(no_readers, -2_146_435_026);
        assert_eq!(dword_to_i32(dword_from_i32(-5)), -5);
        assert_eq!(rv_to_i32(0), 0);
        assert_eq!(check_rv(0), Ok(()));
        assert!(check_rv(1).is_err());
    }

    #[cfg(target_family = "unix")]
    #[test]
    fn test_pcsc_load_errors_and_debug() {
        assert!(PcscLibrary::load("/nonexistent_pcsc_test_lib.so").is_err());
        #[cfg(target_os = "linux")]
        assert!(PcscLibrary::load("libc.so.6").is_err());
        let state = PcscState::default();
        assert!(format!("{state:?}").contains("PcscState"));
        assert_eq!(state.library().unwrap_err(), SCARD_E_NO_SERVICE);
    }

    #[cfg(all(target_os = "macos", target_pointer_width = "64"))]
    #[test]
    fn test_macos_pcsc_abi_layout() {
        assert_eq!(size_of::<ScardReaderState>(), 61);
        assert_eq!(align_of::<ScardReaderState>(), 1);
        assert_eq!(size_of::<ScardIoRequest>(), 8);
    }

    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn test_linux_pcsc_abi_layout() {
        assert_eq!(size_of::<ScardReaderState>(), 80);
        assert_eq!(size_of::<ScardIoRequest>(), 16);
        assert_eq!(size_of::<PcscDword>(), 8);
    }

    #[cfg(all(target_family = "windows", target_pointer_width = "64"))]
    #[test]
    fn test_windows_pcsc_abi_layout() {
        assert_eq!(size_of::<ScardReaderState>(), 64);
        assert_eq!(size_of::<ScardIoRequest>(), 8);
        assert_eq!(size_of::<PcscDword>(), 4);
        assert_eq!(size_of::<PcscContext>(), 8);
    }
}
