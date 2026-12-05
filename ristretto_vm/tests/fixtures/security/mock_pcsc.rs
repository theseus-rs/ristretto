//! A PC/SC reader with a permanently inserted T=1 card for the Unix provider tests.
#![allow(non_snake_case)]
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_os = "macos")]
type Word = u32;
#[cfg(target_os = "macos")]
type Handle = i32;
#[cfg(not(target_os = "macos"))]
type Word = std::ffi::c_ulong;
#[cfg(not(target_os = "macos"))]
type Handle = std::ffi::c_long;

const READER: &[u8] = b"Ristretto reader\0\0";
const ATR: &[u8] = &[0x3b, 0x80, 0x01, 0x81];
const INVALID_HANDLE: Handle = 0x8010_0003u32 as i32 as Handle;
const INSUFFICIENT_BUFFER: Handle = 0x8010_0008u32 as i32 as Handle;
const CONTEXT: Handle = 41;
const CARD: Handle = 73;
static EXCLUSIVE: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[cfg_attr(target_os = "macos", repr(packed))]
pub struct ReaderState {
    reader: *const c_char,
    user: *mut c_void,
    current: Word,
    event: Word,
    atr_len: Word,
    atr: [u8; 33],
}

// PC/SC uses a null destination to query the required length.
unsafe fn output(bytes: &[u8], dst: *mut u8, len: *mut Word) -> Handle {
    let capacity = unsafe { *len } as usize;
    unsafe { *len = bytes.len() as Word };
    if !dst.is_null() {
        if capacity < bytes.len() {
            return INSUFFICIENT_BUFFER;
        }
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn SCardEstablishContext(
    _: Word,
    _: *const c_void,
    _: *const c_void,
    ctx: *mut Handle,
) -> Handle {
    unsafe { *ctx = CONTEXT };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn SCardReleaseContext(ctx: Handle) -> Handle {
    if ctx == CONTEXT { 0 } else { INVALID_HANDLE }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SCardListReaders(
    ctx: Handle,
    _: *const c_char,
    out: *mut c_char,
    len: *mut Word,
) -> Handle {
    if ctx != CONTEXT {
        return INVALID_HANDLE;
    }
    unsafe { output(READER, out.cast(), len) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SCardGetStatusChange(
    ctx: Handle,
    _: Word,
    states: *mut ReaderState,
    count: Word,
) -> Handle {
    if ctx != CONTEXT {
        return INVALID_HANDLE;
    }
    for n in 0..count as usize {
        let state = unsafe { &mut *states.add(n) };
        state.event = 0x22; // SCARD_STATE_CHANGED | SCARD_STATE_PRESENT
        state.atr_len = ATR.len() as Word;
        state.atr[..ATR.len()].copy_from_slice(ATR);
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SCardConnect(
    ctx: Handle,
    reader: *const c_char,
    _: Word,
    protocols: Word,
    card: *mut Handle,
    active: *mut Word,
) -> Handle {
    if ctx != CONTEXT
        || unsafe { CStr::from_ptr(reader) }.to_bytes() != b"Ristretto reader"
        || protocols & 2 == 0
    {
        return INVALID_HANDLE;
    }
    unsafe {
        *card = CARD;
        *active = 2;
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SCardStatus(
    card: Handle,
    reader: *mut c_char,
    reader_len: *mut Word,
    state: *mut Word,
    protocol: *mut Word,
    atr: *mut u8,
    len: *mut Word,
) -> Handle {
    if card != CARD {
        return INVALID_HANDLE;
    }
    unsafe {
        *state = 0x40;
        *protocol = 2;
        if !reader.is_null() && !reader_len.is_null() {
            let rv = output(READER, reader.cast(), reader_len);
            if rv != 0 {
                return rv;
            }
        }
        output(ATR, atr, len)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn SCardBeginTransaction(card: Handle) -> Handle {
    if card != CARD || EXCLUSIVE.swap(true, Ordering::SeqCst) {
        return INVALID_HANDLE;
    }
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn SCardEndTransaction(card: Handle, _: Word) -> Handle {
    if card != CARD || !EXCLUSIVE.swap(false, Ordering::SeqCst) {
        return INVALID_HANDLE;
    }
    0
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SCardTransmit(
    card: Handle,
    _: *const c_void,
    send: *const u8,
    len: Word,
    _: *mut c_void,
    out: *mut u8,
    out_len: *mut Word,
) -> Handle {
    if card != CARD {
        return INVALID_HANDLE;
    }
    let cmd = unsafe { std::slice::from_raw_parts(send, len as usize) };
    let reply: &[u8] = match cmd {
        [0, 0x70, 0, 0, 1] => &[1, 0x90, 0], // open logical channel 1
        [1, 0x70, 0x80, 1] => &[0x90, 0],    // close channel 1
        [channel, 0xca, 0, 0, 2] => &[*channel, 0xab, 0x90, 0],
        _ => &[0x6d, 0], // instruction not supported
    };
    unsafe { output(reply, out, out_len) }
}
#[cfg_attr(target_os = "macos", unsafe(export_name = "SCardControl132"))]
#[cfg_attr(not(target_os = "macos"), unsafe(no_mangle))]
pub unsafe extern "C" fn SCardControl(
    card: Handle,
    code: Word,
    send: *const u8,
    len: Word,
    out: *mut u8,
    capacity: Word,
    actual: *mut Word,
) -> Handle {
    if card != CARD || code != 0x4200_002a {
        return INVALID_HANDLE;
    }
    let bytes = unsafe { std::slice::from_raw_parts(send, len as usize) };
    unsafe {
        *actual = capacity;
        output(bytes, out, actual)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn SCardDisconnect(card: Handle, _: Word) -> Handle {
    if card == CARD { 0 } else { INVALID_HANDLE }
}
