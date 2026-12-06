use ristretto_types::Error::InternalError;
use ristretto_types::{Result, Thread, VM};
use std::mem::size_of;
use std::sync::Arc;

pub(super) fn last_windows_error() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(1)
}

/// Windows file attribute constants.
///
/// See [File Attribute Constants](https://learn.microsoft.com/en-us/windows/win32/fileio/file-attribute-constants).
pub(super) mod file_attribute {
    pub const READONLY: i32 = 0x01;
    pub const HIDDEN: i32 = 0x02;
    pub const SYSTEM: i32 = 0x04;
    pub const DIRECTORY: i32 = 0x10;
    pub const ARCHIVE: i32 = 0x20;
    pub const NORMAL: i32 = 0x80;
}

/// Bit mask for extracting the low 32 bits of a 64-bit file size.
const FILE_SIZE_LOW_MASK: u64 = 0xFFFF_FFFF;

/// Preserves the bit pattern of a Win32 `DWORD` when storing it in Java/native signed memory.
pub(super) fn file_size_dword(value: u64) -> i32 {
    u32::try_from(value & FILE_SIZE_LOW_MASK)
        .unwrap_or_default()
        .cast_signed()
}

#[cfg(target_family = "windows")]
pub(super) fn metadata_file_attributes(metadata: &std::fs::Metadata) -> i32 {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes().cast_signed()
}

#[cfg(not(target_family = "windows"))]
pub(super) fn metadata_file_attributes(metadata: &std::fs::Metadata) -> i32 {
    if metadata.is_dir() {
        let mut attributes = file_attribute::DIRECTORY;
        if metadata.permissions().readonly() {
            attributes |= file_attribute::READONLY;
        }
        attributes
    } else if metadata.permissions().readonly() {
        file_attribute::READONLY
    } else {
        file_attribute::NORMAL
    }
}

#[cfg(target_family = "windows")]
#[expect(unsafe_code)]
pub(super) fn set_windows_file_attributes(
    path: &std::path::Path,
    attributes: i32,
) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::SetFileAttributesW;

    let path: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `path` is NUL-terminated UTF-16 passed to Win32 `SetFileAttributesW`.
    let ok = unsafe { SetFileAttributesW(path.as_ptr(), attributes.cast_unsigned()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_family = "windows"))]
pub(super) fn set_windows_file_attributes(
    path: &std::path::Path,
    attributes: i32,
) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    let mut permissions = metadata.permissions();
    permissions.set_readonly(attributes & file_attribute::READONLY != 0);
    std::fs::set_permissions(path, permissions)
}

/// Read a null-terminated UTF-16 string from native memory at the given address.
pub(super) fn read_native_string<T: Thread + 'static>(
    thread: &Arc<T>,
    address: i64,
    context: &str,
) -> Result<String> {
    let mut path_chars = read_native_wide(thread, address, context)?;
    path_chars.pop();
    String::from_utf16(&path_chars)
        .map_err(|error| InternalError(format!("{context}: invalid UTF-16: {error}")))
}

/// Reads a zero-terminated UTF-16 string, retaining its terminator for Win32 calls.
pub(super) fn read_native_wide<T: Thread + 'static>(
    thread: &Arc<T>,
    address: i64,
    context: &str,
) -> Result<Vec<u16>> {
    let vm = thread.vm()?;
    let native_memory = vm.native_memory();
    let mut path_chars = Vec::new();
    let mut offset = 0i64;
    loop {
        let word = native_memory
            .read_i16(address + offset)
            .ok_or_else(|| InternalError([context, ": bad address"].concat()))?;
        path_chars.push(word.cast_unsigned());
        if word == 0 {
            return Ok(path_chars);
        }
        offset = offset
            .checked_add(2)
            .ok_or_else(|| InternalError([context, ": address overflow"].concat()))?;
    }
}

pub(super) fn wide_string(value: &[u16]) -> String {
    let length = value
        .iter()
        .position(|word| *word == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(value.get(..length).unwrap_or(value))
}

#[expect(unsafe_code)]
pub(super) fn write_native_structure<V: VM + ?Sized, S>(
    vm: &V,
    address: i64,
    structure: &S,
    context: &str,
) -> Result<()> {
    // SAFETY: `structure` is a valid, initialized Win32 struct of `size_of::<S>()` bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(std::ptr::from_ref(structure).cast::<u8>(), size_of::<S>())
    };
    if !vm.native_memory().try_write_bytes(address, bytes) {
        return Err(InternalError(
            [context, ": invalid output address"].concat(),
        ));
    }
    Ok(())
}
