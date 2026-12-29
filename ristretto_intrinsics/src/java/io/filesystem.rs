//! Shared file system utilities used by `java.io.UnixFileSystem` and
//! `java.io.WinNTFileSystem` intrinsic implementations.
//!
//! Each public helper performs the common parameter parsing, file system access, and result
//! conversion so the per-OS intrinsic modules can simply delegate to the matching helper.

#![allow(clippy::unused_async)]

use crate::async_fs;
use bitflags::bitflags;
use ristretto_classloader::{Reference, Value};
use ristretto_types::JavaError::RuntimeException;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
use filetime::FileTime;
#[cfg(not(target_family = "wasm"))]
use std::fs::{FileTimes, set_times};
#[cfg(not(target_family = "wasm"))]
use sysinfo::Disks;

#[cfg(target_family = "unix")]
use std::os::unix::fs::PermissionsExt;

#[cfg(target_family = "unix")]
#[expect(unsafe_code)]
fn check_effective_access(path: &Path, access_mode: FileAccessMode) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut mode = libc::F_OK;
    if access_mode.contains(FileAccessMode::READ) {
        mode |= libc::R_OK;
    }
    if access_mode.contains(FileAccessMode::WRITE) {
        mode |= libc::W_OK;
    }
    if access_mode.contains(FileAccessMode::EXECUTE) {
        mode |= libc::X_OK;
    }

    // AT_EACCESS makes faccessat evaluate the effective uid/gid and supplementary groups,
    // matching the identity the process will use for the subsequent operation. Android does not
    // expose AT_EACCESS; Android application processes use the same real and effective IDs.
    #[cfg(not(target_os = "android"))]
    let flags = libc::AT_EACCESS;
    #[cfg(target_os = "android")]
    let flags = 0;
    // SAFETY: `path` is a valid NUL-terminated CString and `AT_FDCWD` with valid mode/flags is
    // safe to pass to `faccessat`.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), mode, flags) == 0 }
}

fn resolve_path<T: Thread + 'static>(thread: &Arc<T>, path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref();
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let vm = thread.vm()?;
    if let Some(user_dir) = vm.system_properties().get("user.dir") {
        Ok(PathBuf::from(user_dir).join(path))
    } else {
        Ok(path.to_path_buf())
    }
}

bitflags! {
    /// Boolean Attribute Flags.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct BooleanAttributeFlags: i32 {
        const EXISTS = 0x01;
        const REGULAR = 0x02;
        const DIRECTORY = 0x04;
        const HIDDEN = 0x08;
    }
}

bitflags! {
    /// File access mode flags per `java.io.FileSystem`.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct FileAccessMode: i32 {
        const EXECUTE = 0x01;
        const WRITE = 0x02;
        const READ = 0x04;
    }
}

/// Canonicalize a path, even when it (or some of its ancestors) do not exist.
///
/// This mirrors the behavior of `java.io.File#getCanonicalPath()`, which resolves symlinks for
/// the longest existing prefix and then normalizes the remaining components without requiring
/// them to exist on disk.
pub(crate) fn canonicalize_best_effort(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };

    let mut existing = absolute;
    let mut trailing: Vec<std::ffi::OsString> = Vec::new();
    while !existing.as_os_str().is_empty() && !existing.exists() {
        let file_name = match existing.file_name() {
            Some(name) => name.to_os_string(),
            None => break,
        };
        trailing.push(file_name);
        if !existing.pop() {
            break;
        }
    }

    let base = existing.canonicalize().unwrap_or_else(|_| existing.clone());
    let mut result = base;
    for component in trailing.into_iter().rev() {
        if component == std::ffi::OsStr::new("..") {
            result.pop();
        } else if component != std::ffi::OsStr::new(".") {
            result.push(component);
        }
    }

    let result_string = result.to_string_lossy().to_string();
    strip_windows_extended_prefix(&result_string)
}

/// On Windows, [`std::fs::canonicalize`] returns paths prefixed with the extended-length
/// `\\?\` form (or `\\?\UNC\` for UNC paths). The `java.io.File#getCanonicalPath` contract
/// does not include that prefix, so strip it to produce a result that matches the JVM.
fn strip_windows_extended_prefix(path: &str) -> String {
    #[cfg(windows)]
    {
        if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
            return [r"\\", rest].concat();
        }
        if let Some(rest) = path.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    path.to_string()
}

/// Maps an [`std::io::Error`] that occurred while opening a file to the message text used by
/// the JDK's native `open0` implementations.
///
/// The JVM's `FileInputStream`, `FileOutputStream`, and `RandomAccessFile` constructors all
/// throw `FileNotFoundException` for any failure to open the underlying file. The exception
/// message uses the platform's native description for the error code so that callers see the
/// same text as a real JVM running on the host operating system.
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
pub(crate) fn open_error_message(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => not_found_message().to_string(),
        std::io::ErrorKind::PermissionDenied => access_denied_message().to_string(),
        _ => os_error_description(error).unwrap_or_else(|| error.to_string()),
    }
}

/// Returns the platform-specific description for the "file not found" error.
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
pub(crate) fn not_found_message() -> &'static str {
    #[cfg(windows)]
    {
        "The system cannot find the file specified"
    }
    #[cfg(not(windows))]
    {
        "No such file or directory"
    }
}

/// Returns the platform-specific description for the "access denied" error.
#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
pub(crate) fn access_denied_message() -> &'static str {
    #[cfg(windows)]
    {
        "Access is denied"
    }
    #[cfg(not(windows))]
    {
        "Permission denied"
    }
}

#[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
fn os_error_description(error: &std::io::Error) -> Option<String> {
    let raw = error.raw_os_error()?;
    let rendered = std::io::Error::from_raw_os_error(raw).to_string();
    let trimmed = rendered
        .rsplit_once(" (os error")
        .map_or(rendered.as_str(), |(prefix, _)| prefix);
    let trimmed = trimmed.trim_end_matches('.').trim_end();
    Some(trimmed.to_string())
}

pub async fn canonicalize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path = parameters.pop()?.as_string()?;
    let path_buf = resolve_path(&thread, &path)?;
    let canonical_path = canonicalize_best_effort(&path_buf);
    let canonical = canonical_path.to_object(&thread).await?;
    Ok(Some(canonical))
}

pub async fn canonicalize_with_prefix<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path = parameters.pop()?.as_string()?;
    let prefix = parameters.pop()?.as_string()?;
    let prefix = resolve_path(&thread, &prefix)?;
    let joined = prefix.join(&path);
    let canonical_path = canonicalize_best_effort(&joined);
    let canonical = canonical_path.to_object(&thread).await?;
    Ok(Some(canonical))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "shared filesystem implementation keeps the intrinsic calling convention"
)]
pub fn check_access<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let access_mode = FileAccessMode::from_bits_truncate(parameters.pop_int()?);
    let file = parameters.pop()?;
    let file = file.as_object_ref()?;
    let path = file.value("path")?.as_string()?;
    let path = resolve_path(&thread, &path)?;

    #[cfg(target_family = "unix")]
    let allowed = check_effective_access(&path, access_mode);
    #[cfg(not(target_family = "unix"))]
    let allowed = {
        let Ok(metadata) = path.metadata() else {
            return Ok(Some(Value::from(false)));
        };
        let can_read = true;
        let can_write = !metadata.permissions().readonly();
        let can_execute = true;
        (!access_mode.contains(FileAccessMode::READ) || can_read)
            && (!access_mode.contains(FileAccessMode::WRITE) || can_write)
            && (!access_mode.contains(FileAccessMode::EXECUTE) || can_execute)
    };

    Ok(Some(Value::from(allowed)))
}

pub async fn create_directory<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, &path)?;
    let created = async_fs::create_dir(&path).await.is_ok();
    Ok(Some(Value::from(created)))
}

pub async fn create_file_exclusively<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path = parameters.pop()?.as_string()?;
    let resolved_path = resolve_path(&thread, &path)?;
    let created = async_fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&resolved_path)
        .await
        .is_ok();
    Ok(Some(Value::from(created)))
}

pub async fn delete<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, &path)?;
    // Match Windows: a file with an active memory mapping cannot be deleted.
    let vm = thread.vm()?;
    if let Ok(regions) = vm
        .resource_manager()
        .get_or_init(crate::java::nio::mapped_regions::MappedRegions::new)
        && let Ok(canonical) = std::fs::canonicalize(&path)
        && let Some(canonical_str) = canonical.to_str()
        && regions.is_path_mapped(canonical_str)
    {
        return Ok(Some(Value::from(false)));
    }

    let deleted = match async_fs::remove_file(&path).await {
        Ok(()) => true,
        Err(_) => async_fs::remove_dir(&path).await.is_ok(),
    };
    Ok(Some(Value::from(deleted)))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "shared filesystem implementation keeps the intrinsic calling convention"
)]
pub fn get_boolean_attributes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let file = file.as_object_ref()?;
    let path = file.value("path")?.as_string()?;
    let path = resolve_path(&thread, path)?;
    let mut attributes = if path.exists() {
        BooleanAttributeFlags::EXISTS
    } else {
        BooleanAttributeFlags::empty()
    };
    if path.is_file() {
        attributes |= BooleanAttributeFlags::REGULAR;
    }
    if path.is_dir() {
        attributes |= BooleanAttributeFlags::DIRECTORY;
    }
    if path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
    {
        attributes |= BooleanAttributeFlags::HIDDEN;
    }
    Ok(Some(Value::Int(attributes.bits())))
}

pub async fn get_drive_directory<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let drive_number = parameters.pop_int()?;
    let base = b'A';
    let max = b'Z';
    let letter_code = base.saturating_add(u8::try_from(drive_number)?);
    if letter_code > max {
        return Ok(Some(Value::Object(None)));
    }
    let drive_letter = letter_code as char;
    let directory = format!("{drive_letter}:\\");
    let directory_value = directory.to_object(&thread).await?;
    Ok(Some(directory_value))
}

pub async fn get_last_modified_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, &path)?;
    let last_modified = match async_fs::metadata(&path).await {
        Ok(metadata) => i64::try_from(
            metadata
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|error| RuntimeException(error.to_string()))?
                .as_millis(),
        )?,
        Err(_) => 0,
    };
    Ok(Some(Value::Long(last_modified)))
}

pub async fn get_length<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, &path)?;
    let length = match async_fs::metadata(&path).await {
        Ok(metadata) => i64::try_from(metadata.len())?,
        Err(_) => 0,
    };
    Ok(Some(Value::Long(length)))
}

pub fn get_name_max<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _path = parameters.pop()?.as_string()?;
    // The default on windows is 255 characters for the maximum filename length, but this can be
    // extended to 32,767 characters when long paths are enabled.
    // https://learn.microsoft.com/en-us/windows/win32/fileio/maximum-file-path-limitation
    Ok(Some(Value::Long(255)))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "shared filesystem implementation keeps the intrinsic calling convention"
)]
pub fn get_space<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let space_type = parameters.pop_int()?;
    let file = parameters.pop()?;
    let file = file.as_object_ref()?;
    let path = file.value("path")?.as_string()?;
    let path = resolve_path(&thread, path)?;

    #[cfg(not(target_family = "wasm"))]
    let result = {
        let Ok(disks) = Disks::new_with_refreshed_list() else {
            return Ok(Some(Value::Long(0)));
        };
        let disk = disks
            .iter()
            .find(|d| path.starts_with(d.mount_point()))
            .or_else(|| disks.iter().find(|d| d.mount_point() == Path::new("/")));

        if let Some(disk) = disk {
            match space_type {
                0 => i64::try_from(disk.total_space()).unwrap_or(i64::MAX),
                1 | 2 => i64::try_from(disk.available_space()).unwrap_or(i64::MAX),
                _ => 0,
            }
        } else {
            0
        }
    };
    #[cfg(target_family = "wasm")]
    let result = {
        let _ = (space_type, &path);
        0i64
    };

    Ok(Some(Value::Long(result)))
}

pub async fn list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, path)?;

    let mut entries: Vec<Value> = Vec::new();
    let Ok(names) = async_fs::read_dir_names(&path).await else {
        return Ok(Some(Value::Object(None)));
    };
    for file_name in names {
        if let Some(name) = file_name.to_str() {
            let entry_name = name.to_string().to_object(&thread).await?;
            entries.push(entry_name);
        }
    }

    let class = thread.class("[Ljava/lang/String;").await?;
    let reference = Reference::try_from((class, entries))?;
    let paths = Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    Ok(Some(paths))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "shared implementation keeps the intrinsic calling convention"
)]
pub fn list_roots<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let mut count = 0i32;
    for letter in b'A'..=b'Z' {
        let drive = format!("{}:\\", letter as char);
        if Path::new(&drive).exists() {
            count += 1;
        }
    }
    Ok(Some(Value::Int(count)))
}

pub async fn rename<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let destination_file = parameters.pop()?;
    let destination_path = {
        let destination_file = destination_file.as_object_ref()?;
        destination_file.value("path")?.as_string()?
    };
    let destination = resolve_path(&thread, destination_path)?;
    let source_file = parameters.pop()?;
    let source_path = {
        let source_file = source_file.as_object_ref()?;
        source_file.value("path")?.as_string()?
    };
    let source = resolve_path(&thread, source_path)?;
    let success = async_fs::rename(&source, &destination).await.is_ok();
    Ok(Some(Value::from(success)))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "shared filesystem implementation keeps the intrinsic calling convention"
)]
pub fn set_last_modified_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let time = parameters.pop_long()?;
    let file = parameters.pop()?;
    let file = file.as_object_ref()?;
    let path = file.value("path")?.as_string()?;
    let path = resolve_path(&thread, path)?;

    let seconds = time.saturating_div(1000);
    let nanoseconds = u32::try_from(time % 1000)?.saturating_mul(1_000_000);
    #[cfg(not(target_family = "wasm"))]
    let modified = {
        let mtime = FileTime::from_unix_time(seconds, nanoseconds);
        set_times(&path, FileTimes::new().set_modified(mtime.into())).is_ok()
    };
    #[cfg(target_family = "wasm")]
    let modified = {
        let _ = (seconds, nanoseconds, &path);
        false
    };
    Ok(Some(Value::from(modified)))
}

pub async fn set_permission<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let owner_only = parameters.pop_bool()?;
    let enable = parameters.pop_bool()?;
    let access = parameters.pop_int()?;
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, path)?;
    let modified: bool;

    #[cfg(target_family = "unix")]
    {
        let Ok(metadata) = async_fs::metadata(&path).await else {
            return Ok(Some(Value::from(false)));
        };
        let mut permissions = metadata.permissions();
        let mut mode = permissions.mode();

        match access {
            access if access == FileAccessMode::READ.bits() => {
                let read_bit = if owner_only { 0o400 } else { 0o444 };
                if enable {
                    mode |= read_bit;
                } else {
                    mode &= !read_bit;
                }
            }
            access if access == FileAccessMode::WRITE.bits() => {
                let write_bit = if owner_only { 0o200 } else { 0o222 };
                if enable {
                    mode |= write_bit;
                } else {
                    mode &= !write_bit;
                }
            }
            access if access == FileAccessMode::EXECUTE.bits() => {
                let execute_bit = if owner_only { 0o100 } else { 0o111 };
                if enable {
                    mode |= execute_bit;
                } else {
                    mode &= !execute_bit;
                }
            }
            _ => return Ok(Some(Value::from(false))),
        }

        permissions.set_mode(mode);
        modified = async_fs::set_permissions(&path, permissions).await.is_ok();
    }

    #[cfg(not(target_family = "unix"))]
    {
        let _ = owner_only;
        let Ok(metadata) = async_fs::metadata(&path).await else {
            return Ok(Some(Value::from(false)));
        };
        let mut permissions = metadata.permissions();
        modified = match access {
            access if access == FileAccessMode::WRITE.bits() => {
                permissions.set_readonly(!enable);
                async_fs::set_permissions(&path, permissions).await.is_ok()
            }
            // Windows has no notion of separate READ or EXECUTE permission bits. The JDK's
            // `WinNTFileSystem` returns `true` when enabling these (which is always already
            // allowed) and `false` when attempting to disable them.
            access
                if access == FileAccessMode::READ.bits()
                    || access == FileAccessMode::EXECUTE.bits() =>
            {
                enable
            }
            _ => false,
        };
    }

    Ok(Some(Value::from(modified)))
}

pub async fn set_read_only<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let path = {
        let file = file.as_object_ref()?;
        file.value("path")?.as_string()?
    };
    let path = resolve_path(&thread, path)?;
    let Ok(metadata) = async_fs::metadata(&path).await else {
        return Ok(Some(Value::from(false)));
    };
    let mut permissions = metadata.permissions();
    permissions.set_readonly(true);
    let modified = async_fs::set_permissions(&path, permissions).await.is_ok();
    Ok(Some(Value::from(modified)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_windows_extended_prefix() {
        #[cfg(windows)]
        {
            assert_eq!(r"C:\test", strip_windows_extended_prefix(r"\\?\C:\test"));
            assert_eq!(
                r"\\server\share\test",
                strip_windows_extended_prefix(r"\\?\UNC\server\share\test")
            );
        }
        assert_eq!(
            "relative/path",
            strip_windows_extended_prefix("relative/path")
        );
    }

    #[cfg(not(all(target_family = "wasm", not(target_os = "wasi"))))]
    #[test]
    fn test_open_error_message() {
        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "ignored");
        assert_eq!(not_found_message(), open_error_message(&not_found));

        let permission_denied =
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "ignored");
        assert_eq!(
            access_denied_message(),
            open_error_message(&permission_denied)
        );

        let raw_error = std::io::Error::from_raw_os_error(22);
        let message = open_error_message(&raw_error);
        assert_ne!(message, "");
        assert!(!message.contains("(os error"));
        assert!(!message.ends_with('.'));

        let custom_error = std::io::Error::other("custom failure");
        assert_eq!("custom failure", open_error_message(&custom_error));
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_filesystem_shared_helpers() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let sub_dir = dir.path().join("subdir");
        let file_path = dir.path().join("alpha.txt");
        let hidden_path = dir.path().join(".hidden");
        let renamed_path = dir.path().join("beta.txt");

        let make_jfile = |p: &Path| {
            let thread = thread.clone();
            let s = p.to_string_lossy().to_string();
            async move {
                let ps = s.as_str().to_object(&thread).await?;
                thread
                    .object("java/io/File", "Ljava/lang/String;", &[ps])
                    .await
            }
        };

        // canonicalize_best_effort with non-existent trailing `.` and `..` and relative path
        let nonexist = dir
            .path()
            .join("missing_a")
            .join(".")
            .join("..")
            .join("missing_b");
        let canon = canonicalize_best_effort(&nonexist);
        assert!(canon.ends_with("missing_b"));
        assert_ne!(canonicalize_best_effort(Path::new("rel_missing_file")), "");

        let j_sub = make_jfile(&sub_dir).await?;
        let j_file = make_jfile(&file_path).await?;
        let j_hidden = make_jfile(&hidden_path).await?;
        let j_renamed = make_jfile(&renamed_path).await?;
        let j_dir = make_jfile(dir.path()).await?;

        // canonicalize & canonicalize_with_prefix
        let p_str = nonexist
            .to_string_lossy()
            .to_string()
            .to_object(&thread)
            .await?;
        assert!(
            canonicalize(thread.clone(), Parameters::new(vec![p_str]))
                .await?
                .is_some()
        );
        let pref = dir
            .path()
            .to_string_lossy()
            .to_string()
            .to_object(&thread)
            .await?;
        let child = "child.txt".to_object(&thread).await?;
        assert!(
            canonicalize_with_prefix(thread.clone(), Parameters::new(vec![pref, child]))
                .await?
                .is_some()
        );

        // create_directory, create_file_exclusively (true then false)
        assert_eq!(
            create_directory(thread.clone(), Parameters::new(vec![j_sub.clone()])).await?,
            Some(Value::from(true))
        );
        let fp_s = file_path
            .to_string_lossy()
            .to_string()
            .to_object(&thread)
            .await?;
        assert_eq!(
            create_file_exclusively(thread.clone(), Parameters::new(vec![fp_s.clone()])).await?,
            Some(Value::from(true))
        );
        assert_eq!(
            create_file_exclusively(thread.clone(), Parameters::new(vec![fp_s])).await?,
            Some(Value::from(false))
        );
        std::fs::write(&file_path, b"12345")?;
        std::fs::write(&hidden_path, b"h")?;

        // get_boolean_attributes (file, dir, hidden, missing)
        let f_attrs =
            get_boolean_attributes(thread.clone(), Parameters::new(vec![j_file.clone()]))?
                .expect("attrs")
                .as_i32()?;
        assert_eq!(
            f_attrs,
            (BooleanAttributeFlags::EXISTS | BooleanAttributeFlags::REGULAR).bits()
        );
        let d_attrs = get_boolean_attributes(thread.clone(), Parameters::new(vec![j_sub.clone()]))?
            .expect("d_attrs")
            .as_i32()?;
        assert_eq!(
            d_attrs,
            (BooleanAttributeFlags::EXISTS | BooleanAttributeFlags::DIRECTORY).bits()
        );
        let h_attrs =
            get_boolean_attributes(thread.clone(), Parameters::new(vec![j_hidden.clone()]))?
                .expect("h_attrs")
                .as_i32()?;
        assert_ne!(h_attrs & BooleanAttributeFlags::HIDDEN.bits(), 0);
        let m_attrs =
            get_boolean_attributes(thread.clone(), Parameters::new(vec![j_renamed.clone()]))?
                .expect("m_attrs")
                .as_i32()?;
        assert_eq!(m_attrs, 0);

        // check_access (READ, WRITE, EXECUTE)
        for mode in [
            FileAccessMode::READ,
            FileAccessMode::WRITE,
            FileAccessMode::EXECUTE,
        ] {
            let _ = check_access(
                thread.clone(),
                Parameters::new(vec![j_file.clone(), Value::Int(mode.bits())]),
            )?;
        }

        // get_drive_directory, get_name_max, list_roots, get_space (0,1,2,99)
        let drv0 = get_drive_directory(thread.clone(), Parameters::new(vec![Value::Int(0)]))
            .await?
            .expect("drv0");
        assert_eq!(drv0.as_string()?, "A:\\");
        assert_eq!(
            get_drive_directory(thread.clone(), Parameters::new(vec![Value::Int(30)])).await?,
            Some(Value::Object(None))
        );
        let nm_arg = "/tmp".to_object(&thread).await?;
        assert_eq!(
            get_name_max(thread.clone(), Parameters::new(vec![nm_arg]))?,
            Some(Value::Long(255))
        );
        let _ = list_roots(thread.clone(), Parameters::default())?;
        for st in [0, 1, 2, 99] {
            let sp = get_space(
                thread.clone(),
                Parameters::new(vec![j_dir.clone(), Value::Int(st)]),
            )?
            .expect("space")
            .as_i64()?;
            if st == 99 {
                assert_eq!(sp, 0);
            }
        }

        // get_length & get_last_modified_time (existing & missing) & set_last_modified_time
        assert_eq!(
            get_length(thread.clone(), Parameters::new(vec![j_file.clone()])).await?,
            Some(Value::Long(5))
        );
        assert_eq!(
            get_length(thread.clone(), Parameters::new(vec![j_renamed.clone()])).await?,
            Some(Value::Long(0))
        );
        assert!(
            get_last_modified_time(thread.clone(), Parameters::new(vec![j_file.clone()]))
                .await?
                .expect("mtime")
                .as_i64()?
                > 0
        );
        assert_eq!(
            get_last_modified_time(thread.clone(), Parameters::new(vec![j_renamed.clone()]))
                .await?,
            Some(Value::Long(0))
        );
        assert_eq!(
            set_last_modified_time(
                thread.clone(),
                Parameters::new(vec![j_file.clone(), Value::Long(1_700_000_000_500)]),
            )?,
            Some(Value::from(!cfg!(target_family = "wasm")))
        );

        // list (dir & non-dir)
        let entries = list(thread.clone(), Parameters::new(vec![j_dir]))
            .await?
            .expect("list");
        assert_ne!(entries.as_class_vec_ref()?.1, [] as [Value; 0]);
        assert_eq!(
            list(thread.clone(), Parameters::new(vec![j_file.clone()])).await?,
            Some(Value::Object(None))
        );

        // set_permission (READ, WRITE, EXECUTE, owner_only true/false, enable true/false, invalid, missing)
        for access in [
            FileAccessMode::READ.bits(),
            FileAccessMode::WRITE.bits(),
            FileAccessMode::EXECUTE.bits(),
        ] {
            for (enable, owner_only) in [(false, true), (true, false), (true, true)] {
                let expected = if cfg!(target_family = "unix") {
                    true
                } else if cfg!(target_family = "wasm") {
                    enable && access != FileAccessMode::WRITE.bits()
                } else {
                    enable || access == FileAccessMode::WRITE.bits()
                };
                assert_eq!(
                    set_permission(
                        thread.clone(),
                        Parameters::new(vec![
                            j_file.clone(),
                            Value::Int(access),
                            Value::from(enable),
                            Value::from(owner_only),
                        ]),
                    )
                    .await?,
                    Some(Value::from(expected))
                );
            }
        }
        assert_eq!(
            set_permission(
                thread.clone(),
                Parameters::new(vec![
                    j_file.clone(),
                    Value::Int(999),
                    Value::from(true),
                    Value::from(true),
                ]),
            )
            .await?,
            Some(Value::from(false))
        );
        assert_eq!(
            set_permission(
                thread.clone(),
                Parameters::new(vec![
                    j_renamed.clone(),
                    Value::Int(FileAccessMode::READ.bits()),
                    Value::from(true),
                    Value::from(true),
                ]),
            )
            .await?,
            Some(Value::from(false))
        );

        // set_read_only (existing & missing)
        assert_eq!(
            set_read_only(thread.clone(), Parameters::new(vec![j_hidden.clone()])).await?,
            Some(Value::from(!cfg!(target_family = "wasm")))
        );
        assert_eq!(
            set_read_only(thread.clone(), Parameters::new(vec![j_renamed.clone()])).await?,
            Some(Value::from(false))
        );

        // rename & delete (file, dir, missing)
        assert_eq!(
            rename(
                thread.clone(),
                Parameters::new(vec![j_file, j_renamed.clone()]),
            )
            .await?,
            Some(Value::from(true))
        );
        assert_eq!(
            delete(thread.clone(), Parameters::new(vec![j_renamed.clone()])).await?,
            Some(Value::from(true))
        );
        assert_eq!(
            delete(thread.clone(), Parameters::new(vec![j_sub])).await?,
            Some(Value::from(true))
        );
        assert_eq!(
            delete(thread, Parameters::new(vec![j_renamed])).await?,
            Some(Value::from(false))
        );
        Ok(())
    }
}
