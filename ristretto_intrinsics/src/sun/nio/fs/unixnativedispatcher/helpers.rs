use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::{Result, VM};
#[cfg(target_family = "unix")]
use std::ffi::CString;
#[cfg(target_family = "unix")]
use std::os::unix::fs::MetadataExt;

#[cfg(target_family = "unix")]
#[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
pub(super) fn set_unix_metadata_fields(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    metadata: &std::fs::Metadata,
) -> Result<()> {
    object.set_value("st_mode", Value::Int(metadata.mode() as i32))?;
    object.set_value("st_ino", Value::Long(metadata.ino() as i64))?;
    object.set_value("st_dev", Value::Long(metadata.dev() as i64))?;
    object.set_value("st_rdev", Value::Long(metadata.rdev() as i64))?;
    object.set_value("st_nlink", Value::Int(metadata.nlink() as i32))?;
    object.set_value("st_uid", Value::Int(metadata.uid() as i32))?;
    object.set_value("st_gid", Value::Int(metadata.gid() as i32))?;
    object.set_value("st_size", Value::Long(metadata.size() as i64))?;
    object.set_value("st_atime_sec", Value::Long(metadata.atime()))?;
    object.set_value("st_atime_nsec", Value::Long(metadata.atime_nsec()))?;
    object.set_value("st_mtime_sec", Value::Long(metadata.mtime()))?;
    object.set_value("st_mtime_nsec", Value::Long(metadata.mtime_nsec()))?;
    object.set_value("st_ctime_sec", Value::Long(metadata.ctime()))?;
    object.set_value("st_ctime_nsec", Value::Long(metadata.ctime_nsec()))?;
    Ok(())
}

#[cfg(target_family = "unix")]
#[cfg_attr(target_os = "macos", expect(clippy::cast_possible_wrap))]
pub(super) fn set_stat_fields(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    stat: &libc::stat,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    let (mode, inode, device, raw_device, link_count, user_id, group_id) = (
        i32::from(stat.st_mode),
        stat.st_ino as i64,
        i64::from(stat.st_dev),
        i64::from(stat.st_rdev),
        i32::from(stat.st_nlink),
        stat.st_uid as i32,
        stat.st_gid as i32,
    );
    #[cfg(not(target_os = "macos"))]
    let (mode, inode, device, raw_device, link_count, user_id, group_id) = (
        wrapping_i32_from_unsigned(stat.st_mode),
        wrapping_i64_from_unsigned(stat.st_ino),
        wrapping_i64_from_unsigned(stat.st_dev),
        wrapping_i64_from_unsigned(stat.st_rdev),
        wrapping_i32_from_unsigned(stat.st_nlink),
        wrapping_i32_from_unsigned(stat.st_uid),
        wrapping_i32_from_unsigned(stat.st_gid),
    );
    object.set_value("st_mode", Value::Int(mode))?;
    object.set_value("st_ino", Value::Long(inode))?;
    object.set_value("st_dev", Value::Long(device))?;
    object.set_value("st_rdev", Value::Long(raw_device))?;
    object.set_value("st_nlink", Value::Int(link_count))?;
    object.set_value("st_uid", Value::Int(user_id))?;
    object.set_value("st_gid", Value::Int(group_id))?;
    #[cfg(target_os = "netbsd")]
    let (access_nsec, modification_nsec, change_nsec) =
        (stat.st_atimensec, stat.st_mtimensec, stat.st_ctimensec);
    #[cfg(not(target_os = "netbsd"))]
    let (access_nsec, modification_nsec, change_nsec) =
        (stat.st_atime_nsec, stat.st_mtime_nsec, stat.st_ctime_nsec);
    object.set_value("st_size", Value::Long(platform_signed_to_i64(stat.st_size)))?;
    object.set_value(
        "st_atime_sec",
        Value::Long(platform_signed_to_i64(stat.st_atime)),
    )?;
    object.set_value(
        "st_atime_nsec",
        Value::Long(platform_signed_to_i64(access_nsec)),
    )?;
    object.set_value(
        "st_mtime_sec",
        Value::Long(platform_signed_to_i64(stat.st_mtime)),
    )?;
    object.set_value(
        "st_mtime_nsec",
        Value::Long(platform_signed_to_i64(modification_nsec)),
    )?;
    object.set_value(
        "st_ctime_sec",
        Value::Long(platform_signed_to_i64(stat.st_ctime)),
    )?;
    object.set_value(
        "st_ctime_nsec",
        Value::Long(platform_signed_to_i64(change_nsec)),
    )?;
    #[cfg(target_os = "macos")]
    set_birthtime_fields(object, stat.st_birthtime, stat.st_birthtime_nsec, true)?;
    #[cfg(not(target_os = "macos"))]
    set_birthtime_fields(object, 0, 0, false)?;
    Ok(())
}

#[cfg(target_family = "unix")]
pub(super) fn platform_signed_to_i64<T: Into<i64>>(value: T) -> i64 {
    value.into()
}

#[cfg(target_family = "unix")]
pub(super) fn platform_time_component<T: TryFrom<i64> + Default>(value: i64) -> T {
    T::try_from(value).unwrap_or_default()
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
fn wrapping_i32_from_unsigned<T: Into<u64>>(value: T) -> i32 {
    truncating_i32_from_u64(value.into())
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
fn wrapping_i64_from_unsigned<T: Into<u64>>(value: T) -> i64 {
    wrapping_i64_from_u64(value.into())
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
#[expect(clippy::cast_possible_truncation)]
const fn truncating_i32_from_u64(value: u64) -> i32 {
    value as i32
}

#[cfg(all(target_family = "unix", not(target_os = "macos")))]
#[expect(clippy::cast_possible_wrap)]
const fn wrapping_i64_from_u64(value: u64) -> i64 {
    value as i64
}

fn set_optional_field(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    name: &str,
    value: Value,
) -> Result<()> {
    let fields = object.class().object_field_layout()?;
    if fields.iter().any(|field| field.name() == name) {
        object.set_value(name, value)?;
    }
    Ok(())
}

pub(super) fn set_birthtime_fields(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    seconds: i64,
    nanoseconds: i64,
    available: bool,
) -> Result<()> {
    object.set_value("st_birthtime_sec", Value::Long(seconds))?;
    set_optional_field(object, "st_birthtime_nsec", Value::Long(nanoseconds))?;
    set_optional_field(object, "birthtime_available", Value::from(available))
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) fn linux_statx_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

    *SUPPORTED.get_or_init(|| {
        #[expect(unsafe_code)]
        // SAFETY: `libc::statx` is a plain C struct where an all-zero representation is valid.
        let mut attributes: libc::statx = unsafe { std::mem::zeroed() };
        #[expect(unsafe_code)]
        // SAFETY: `SYS_statx` is invoked with `AT_FDCWD`, a static NUL-terminated path, valid
        // flags/mask, and a writable `libc::statx` pointer.
        let result = unsafe {
            libc::syscall(
                libc::SYS_statx,
                libc::AT_FDCWD,
                c".".as_ptr(),
                libc::AT_STATX_SYNC_AS_STAT,
                libc::STATX_BASIC_STATS | libc::STATX_BTIME,
                &raw mut attributes,
            )
        };
        result == 0
    })
}

#[cfg(all(target_os = "linux", not(target_env = "gnu")))]
pub(super) const fn linux_statx_supported() -> bool {
    false
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(super) fn set_linux_birthtime_fields(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    directory_fd: i32,
    path: &std::ffi::CStr,
    flags: i32,
) -> Result<()> {
    if !linux_statx_supported() {
        return set_birthtime_fields(object, 0, 0, false);
    }
    #[expect(unsafe_code)]
    // SAFETY: `libc::statx` is a plain C struct where an all-zero representation is valid.
    let mut attributes: libc::statx = unsafe { std::mem::zeroed() };
    #[expect(unsafe_code)]
    // SAFETY: `path` is a valid NUL-terminated CStr and `attributes` is a writable `libc::statx`.
    let result = unsafe {
        libc::syscall(
            libc::SYS_statx,
            directory_fd,
            path.as_ptr(),
            flags | libc::AT_STATX_SYNC_AS_STAT,
            libc::STATX_BTIME,
            &raw mut attributes,
        )
    };
    let available = result == 0 && attributes.stx_mask & libc::STATX_BTIME != 0;
    if available {
        set_birthtime_fields(
            object,
            attributes.stx_btime.tv_sec,
            i64::from(attributes.stx_btime.tv_nsec),
            true,
        )
    } else {
        set_birthtime_fields(object, 0, 0, false)
    }
}

#[cfg(all(target_os = "linux", not(target_env = "gnu")))]
pub(super) fn set_linux_birthtime_fields(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    _directory_fd: i32,
    _path: &std::ffi::CStr,
    _flags: i32,
) -> Result<()> {
    set_birthtime_fields(object, 0, 0, false)
}

/// Convert a [`std::time::SystemTime`] into seconds/nanoseconds since the Unix epoch.
#[cfg(not(target_family = "unix"))]
fn system_time_parts(time: std::io::Result<std::time::SystemTime>) -> (i64, i64) {
    use std::time::UNIX_EPOCH;
    match time.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
        #[expect(clippy::cast_possible_wrap)]
        Some(duration) => (
            duration.as_secs() as i64,
            i64::from(duration.subsec_nanos()),
        ),
        None => (0, 0),
    }
}

/// Populate the `UnixFileAttributes` fields on platforms without a native `stat`
/// (for example WASM/WASI and Windows).
///
/// The JDK's `sun.nio.fs` code classifies a file by inspecting the type bits of
/// `st_mode` (`S_IFMT`) and reads `st_size` for the file length. Deriving these
/// from the portable [`std::fs::Metadata`] lets file-type detection (such as the
/// run-time image probe `Files.isRegularFile(<java.home>/lib/modules)`) work on
/// WASM, where the unix `stat0` syscall is unavailable.
#[cfg(not(target_family = "unix"))]
#[expect(clippy::cast_possible_wrap)]
pub(super) fn set_unix_metadata_fields(
    object: &mut ristretto_classloader::FlatObjectView<'_>,
    metadata: &std::fs::Metadata,
) -> Result<()> {
    let mode = portable_file_mode(metadata);

    let access_time = system_time_parts(metadata.accessed());
    let modify_time = system_time_parts(metadata.modified());

    object.set_value("st_mode", Value::Int(mode))?;
    object.set_value("st_ino", Value::Long(0))?;
    object.set_value("st_dev", Value::Long(0))?;
    object.set_value("st_rdev", Value::Long(0))?;
    object.set_value("st_nlink", Value::Int(1))?;
    object.set_value("st_uid", Value::Int(0))?;
    object.set_value("st_gid", Value::Int(0))?;
    object.set_value("st_size", Value::Long(metadata.len() as i64))?;
    object.set_value("st_atime_sec", Value::Long(access_time.0))?;
    object.set_value("st_atime_nsec", Value::Long(access_time.1))?;
    object.set_value("st_mtime_sec", Value::Long(modify_time.0))?;
    object.set_value("st_mtime_nsec", Value::Long(modify_time.1))?;
    object.set_value("st_ctime_sec", Value::Long(modify_time.0))?;
    object.set_value("st_ctime_nsec", Value::Long(modify_time.1))?;
    Ok(())
}

#[cfg(not(target_family = "unix"))]
pub(super) fn portable_file_mode(metadata: &std::fs::Metadata) -> i32 {
    const S_IFDIR: i32 = 0o040_000;
    const S_IFREG: i32 = 0o100_000;
    const S_IFLNK: i32 = 0o120_000;

    let file_type = metadata.file_type();
    if file_type.is_dir() {
        S_IFDIR | 0o755
    } else if file_type.is_symlink() {
        S_IFLNK | 0o777
    } else {
        S_IFREG | 0o644
    }
}

/// Read a null-terminated path from native memory without applying UTF-8 conversion. Unix file
/// names are byte strings and `OpenJDK` uses `sun.jnu.encoding` only at the Java boundary.
pub(super) fn read_native_path<V: VM>(vm: &V, address: i64) -> Result<Vec<u8>> {
    vm.native_memory()
        .try_read_cstring(address)
        .ok_or_else(|| InternalError(format!("Invalid native path address: {address}")))
}

#[cfg(target_family = "unix")]
pub(super) fn path_from_bytes(path: &[u8]) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(path.to_vec()).into()
}

#[cfg(not(target_family = "unix"))]
pub(super) fn path_from_bytes(path: &[u8]) -> std::path::PathBuf {
    std::path::PathBuf::from(String::from_utf8_lossy(path).into_owned())
}

/// Get errno from last OS error
#[cfg(target_family = "unix")]
pub(super) fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(5)
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code)]
pub(super) fn clear_errno() {
    // SAFETY: `__errno_location` returns a valid pointer to the current thread's `errno`.
    unsafe {
        *libc::__errno_location() = 0;
    }
}

#[cfg(target_os = "macos")]
#[expect(unsafe_code)]
pub(super) fn clear_errno() {
    // SAFETY: `__error` returns a valid pointer to the current thread's `errno`.
    unsafe {
        *libc::__error() = 0;
    }
}

#[cfg(all(
    target_family = "unix",
    not(any(target_os = "linux", target_os = "macos"))
))]
pub(super) fn clear_errno() {}

/// Translate a Rust I/O error into a Linux-style `errno` value.
///
/// On WASM/WASI `std::io::Error::raw_os_error` reports WASI error numbers (for example
/// `ENOENT` is 44), but the cached Linux JDK class files interpret the `errno` returned by these
/// intrinsics as Linux values (`ENOENT` is 2). Mapping through `ErrorKind` lets the portable
/// `std::fs` based intrinsics return the constants the JDK's Unix `sun.nio.fs` code expects.
#[cfg(target_family = "wasm")]
pub(super) fn wasm_linux_errno(error: &std::io::Error) -> i32 {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => 2,          // ENOENT
        ErrorKind::PermissionDenied => 13, // EACCES
        ErrorKind::AlreadyExists => 17,    // EEXIST
        _ => error.raw_os_error().unwrap_or(2),
    }
}

/// Convert a path string to a `CString` for libc calls
#[cfg(target_family = "unix")]
pub(super) fn to_cstring(path: &[u8]) -> Result<CString> {
    CString::new(path).map_err(|e| InternalError(format!("Invalid path (contains null byte): {e}")))
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
/// Write a null-terminated C string into native memory and return its address.
pub(super) fn write_cstring_to_native<V: VM>(vm: &V, s: &str) -> i64 {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    let addr = vm
        .native_memory()
        .allocate(bytes.len())
        .expect("native memory allocation");
    vm.native_memory().write_bytes(addr, &bytes);
    addr
}
