#[cfg(any(target_family = "unix", target_os = "wasi"))]
use super::super::common::throw_unix_exception;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
use super::super::managed_files;
#[cfg(target_os = "wasi")]
use super::helpers::portable_file_mode;
#[cfg(not(target_os = "linux"))]
use super::helpers::set_birthtime_fields;
#[cfg(target_os = "linux")]
use super::helpers::set_linux_birthtime_fields;
#[cfg(target_family = "wasm")]
use super::helpers::wasm_linux_errno;
#[cfg(target_family = "unix")]
use super::helpers::{last_errno, platform_time_component, set_stat_fields, to_cstring};
use super::helpers::{path_from_bytes, read_native_path, set_unix_metadata_fields};
use ristretto_classfile::JAVA_21;
#[cfg(target_family = "unix")]
use ristretto_classfile::JAVA_25;
#[cfg(target_family = "unix")]
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
#[cfg(any(target_family = "unix", target_os = "wasi"))]
use ristretto_classfile::VersionSpecification::{Any, Between, LessThanOrEqual};
#[cfg(any(target_family = "unix", target_os = "wasi"))]
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::Thread;
#[cfg(target_family = "unix")]
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
#[cfg(target_family = "unix")]
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.access0(JI)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn access_0_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let amode = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result = unsafe { libc::access(c_path.as_ptr(), amode) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = amode;
        if std::path::Path::new(&path_str).exists() {
            Ok(None)
        } else {
            Err(throw_unix_exception(&thread, 2).await)
        }
    }
}

#[cfg(target_os = "wasi")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.access0(JI)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn access_0_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    match access_0_1(thread.clone(), parameters)? {
        Some(Value::Int(0)) => Ok(None),
        Some(Value::Int(errno)) => Err(throw_unix_exception(&thread, errno).await),
        _ => Err(InternalError("access0: invalid result".to_string())),
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.access0(JI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn access_0_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let path_bytes = read_native_path(&*vm, path_address)?;
    let path = to_cstring(&path_bytes)?;
    #[expect(unsafe_code)]
    // SAFETY: `path` is a valid NUL-terminated CString.
    let result = unsafe { libc::access(path.as_ptr(), mode) };
    let errno = if result == 0 { 0 } else { last_errno() };
    Ok(Some(Value::Int(errno)))
}

#[cfg(target_os = "wasi")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.access0(JI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn access_0_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path = path_from_bytes(&read_native_path(&*vm, address)?);
    let check = (|| -> std::io::Result<i32> {
        let metadata = std::fs::metadata(&path)?;
        // WASI exposes file capabilities, but cannot execute a native file.
        if mode & 1 != 0 || mode & !7 != 0 {
            return Ok(13 /* EACCES */);
        }
        if mode & 4 != 0 {
            if metadata.is_dir() {
                let _entries = std::fs::read_dir(&path)?;
            } else {
                let _file = std::fs::File::open(&path)?;
            }
        }
        if mode & 2 != 0 {
            if metadata.is_dir() {
                return Ok(if metadata.permissions().readonly() {
                    13 /* EACCES */
                } else {
                    0
                });
            }
            let _file = std::fs::OpenOptions::new().write(true).open(&path)?;
        }
        Ok(0)
    })();
    let errno = match check {
        Ok(code) => code,
        Err(error) => wasm_linux_errno(&error),
    };
    Ok(Some(Value::Int(errno)))
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.chmod0(JI)V", Any)]
pub async fn chmod_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(clippy::cast_sign_loss, unsafe_code)]
        #[cfg_attr(target_os = "macos", expect(clippy::cast_possible_truncation))]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result = unsafe { libc::chmod(c_path.as_ptr(), mode as libc::mode_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = mode;
        Err(InternalError(
            "chmod is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.chown0(JII)V", Any)]
pub async fn chown_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gid = parameters.pop_int()?;
    let uid = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result =
            unsafe { libc::chown(c_path.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (uid, gid);
        Err(InternalError(
            "chown is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.exists0(J)Z",
    Between(JAVA_11, JAVA_17)
)]
pub fn exists_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;
    let exists = path_from_bytes(&path_str).exists();
    Ok(Some(Value::from(exists)))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fchmod(II)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn fchmod<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fchmod_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fchmod0(II)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn fchmod_0<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        #[expect(clippy::cast_sign_loss, unsafe_code)]
        #[cfg_attr(target_os = "macos", expect(clippy::cast_possible_truncation))]
        // SAFETY: `fchmod` takes only scalar arguments and returns `-1` with errno on invalid fds.
        let result = unsafe { libc::fchmod(fd, mode as libc::mode_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, mode);
        Err(InternalError(
            "fchmod is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.fchmodat0(IJII)V", Equal(JAVA_25))]
pub async fn fchmodat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_int()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let mode = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let dirfd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(clippy::cast_sign_loss, unsafe_code)]
        #[cfg_attr(target_os = "macos", expect(clippy::cast_possible_truncation))]
        // SAFETY: `c_path` is a valid NUL-terminated CString; invalid `dirfd` fails with errno.
        let result = unsafe { libc::fchmodat(dirfd, c_path.as_ptr(), mode as libc::mode_t, flags) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (dirfd, flags);
        Err(InternalError(
            "fchmodat is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fchmodatNoFollowSupported0()Z",
    Equal(JAVA_25)
)]
pub fn fchmodat_no_follow_supported_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "macos")]
    {
        Ok(Some(Value::from(true)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Some(Value::from(false)))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fchown(III)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn fchown<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fchown_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fchown0(III)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn fchown_0<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gid = parameters.pop_int()?;
    let uid = parameters.pop_int()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        #[expect(unsafe_code)]
        // SAFETY: `fchown` takes only scalar arguments and returns `-1` with errno on invalid fds.
        let result = unsafe { libc::fchown(fd, uid as libc::uid_t, gid as libc::gid_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, uid, gid);
        Err(InternalError(
            "fchown is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fstat(ILsun/nio/fs/UnixFileAttributes;)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn fstat<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fstat_0(thread, parameters).await
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fstat0(ILsun/nio/fs/UnixFileAttributes;)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn fstat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attributes = parameters.pop()?;
    if attributes.is_null() {
        return Err(NullPointerException(Some("attributes is null".to_string())).into());
    }
    let fd = parameters.pop_int()?;

    let vm = thread.vm()?;
    let metadata = match managed_files::metadata(&*vm, i64::from(fd)).await {
        Ok(m) => m,
        Err(e) => {
            #[cfg(target_family = "unix")]
            let errno = e.raw_os_error().unwrap_or(9 /* EBADF */);
            #[cfg(target_os = "wasi")]
            let errno = wasm_linux_errno(&e);
            return Err(throw_unix_exception(&thread, errno).await);
        }
    };

    let mut guard = attributes.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
        return Err(InternalError(
            "fstat0: attributes is not an object".to_string(),
        ));
    };

    set_unix_metadata_fields(object, &metadata)?;

    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        set_birthtime_fields(
            object,
            metadata.st_birthtime(),
            metadata.st_birthtime_nsec(),
            true,
        )?;
    }
    #[cfg(target_os = "linux")]
    {
        set_linux_birthtime_fields(object, fd, c"", libc::AT_EMPTY_PATH)?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        set_birthtime_fields(object, 0, 0, false)?;
    }

    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fstatat0(IJILsun/nio/fs/UnixFileAttributes;)V",
    Any
)]
pub async fn fstatat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attributes = parameters.pop()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let flag = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let dfd = parameters.pop_int()?;

    if attributes.is_null() {
        return Err(NullPointerException(Some("attributes is null".to_string())).into());
    }

    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    let path = to_cstring(&path_str)?;
    #[expect(unsafe_code)]
    // SAFETY: `libc::stat` is a plain C struct where an all-zero representation is valid.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    #[expect(unsafe_code)]
    // SAFETY: `path` is a valid NUL-terminated CString and `stat` is a writable `libc::stat`.
    let result = unsafe { libc::fstatat(dfd, path.as_ptr(), &raw mut stat, flag) };
    if result < 0 {
        return Err(throw_unix_exception(&thread, last_errno()).await);
    }

    let mut guard = attributes.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
        return Err(InternalError(
            "fstatat0: attributes is not an object".to_string(),
        ));
    };

    set_stat_fields(object, &stat)?;

    #[cfg(target_os = "linux")]
    set_linux_birthtime_fields(object, dfd, &path, flag)?;

    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.futimens(IJJ)V", Equal(JAVA_17))]
pub async fn futimens<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    futimens_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
async fn flush_and_lease_for_timestamp<T: Thread + 'static>(
    thread: &Arc<T>,
    file_handles: &ristretto_types::handles::FileHandleManager,
    fd: i32,
) -> Result<Option<impl std::ops::DerefMut<Target = ristretto_types::handles::FileHandle> + 'static>>
{
    match managed_files::flush_and_lease(file_handles, i64::from(fd)).await {
        Ok(lease) => Ok(lease),
        Err(error) => {
            Err(throw_unix_exception(thread, error.raw_os_error().unwrap_or(libc::EIO)).await)
        }
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.futimens0(IJJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn futimens_0<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modification_time = parameters.pop_long()?;
    let access_time = parameters.pop_long()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        let _lease = flush_and_lease_for_timestamp(&thread, vm.file_handles(), fd).await?;
        let times = [
            libc::timespec {
                tv_sec: platform_time_component(access_time / 1_000_000_000),
                tv_nsec: platform_time_component(access_time % 1_000_000_000),
            },
            libc::timespec {
                tv_sec: platform_time_component(modification_time / 1_000_000_000),
                tv_nsec: platform_time_component(modification_time % 1_000_000_000),
            },
        ];
        #[expect(unsafe_code)]
        // SAFETY: `times` is a valid 2-element `libc::timespec` array as required by `futimens`.
        let result = unsafe { libc::futimens(fd, times.as_ptr()) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, access_time, modification_time);
        Err(InternalError(
            "futimens is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.futimes(IJJ)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn futimes<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    futimes_0(thread, parameters).await
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.futimes0(IJJ)V", Equal(JAVA_21))]
pub async fn futimes_0<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modification_time = parameters.pop_long()?;
    let access_time = parameters.pop_long()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        let vm = thread.vm()?;
        let _lease = flush_and_lease_for_timestamp(&thread, vm.file_handles(), fd).await?;
        #[cfg(not(any(target_os = "android", target_os = "illumos", target_os = "solaris")))]
        let times = [
            libc::timeval {
                tv_sec: platform_time_component(access_time / 1_000_000),
                tv_usec: platform_time_component(access_time % 1_000_000),
            },
            libc::timeval {
                tv_sec: platform_time_component(modification_time / 1_000_000),
                tv_usec: platform_time_component(modification_time % 1_000_000),
            },
        ];
        #[cfg(any(target_os = "android", target_os = "illumos", target_os = "solaris"))]
        let times = [
            libc::timespec {
                tv_sec: platform_time_component(access_time / 1_000_000),
                tv_nsec: platform_time_component((access_time % 1_000_000) * 1_000),
            },
            libc::timespec {
                tv_sec: platform_time_component(modification_time / 1_000_000),
                tv_nsec: platform_time_component((modification_time % 1_000_000) * 1_000),
            },
        ];
        #[expect(unsafe_code)]
        #[cfg(not(any(target_os = "android", target_os = "illumos", target_os = "solaris")))]
        // SAFETY: `times` is a valid 2-element `libc::timeval` array as required by `futimes`.
        let result = unsafe { libc::futimes(fd, times.as_ptr()) };
        #[expect(unsafe_code)]
        #[cfg(any(target_os = "android", target_os = "illumos", target_os = "solaris"))]
        // SAFETY: `times` is a valid 2-element `libc::timespec` array as required by `futimens`.
        let result = unsafe { libc::futimens(fd, times.as_ptr()) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, access_time, modification_time);
        Err(InternalError(
            "futimes is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.lchown0(JII)V", Any)]
pub async fn lchown_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gid = parameters.pop_int()?;
    let uid = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result =
            unsafe { libc::lchown(c_path.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (uid, gid);
        Err(InternalError(
            "lchown is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.lstat0(JLsun/nio/fs/UnixFileAttributes;)V",
    Any
)]
pub async fn lstat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attributes = parameters.pop()?;
    let path_address = parameters.pop_long()?;

    if attributes.is_null() {
        return Err(NullPointerException(Some("attributes is null".to_string())).into());
    }

    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    let metadata = match std::fs::symlink_metadata(path_from_bytes(&path_str)) {
        Ok(m) => m,
        Err(e) => {
            #[cfg(target_os = "wasi")]
            let errno = wasm_linux_errno(&e);
            #[cfg(not(target_os = "wasi"))]
            let errno = e.raw_os_error().unwrap_or(2);
            return Err(throw_unix_exception(&thread, errno).await);
        }
    };

    let mut guard = attributes.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
        return Err(InternalError(
            "lstat0: attributes is not an object".to_string(),
        ));
    };

    set_unix_metadata_fields(object, &metadata)?;

    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        set_birthtime_fields(
            object,
            metadata.st_birthtime(),
            metadata.st_birthtime_nsec(),
            true,
        )?;
    }
    #[cfg(target_os = "linux")]
    {
        let path = to_cstring(&path_str)?;
        set_linux_birthtime_fields(object, libc::AT_FDCWD, &path, libc::AT_SYMLINK_NOFOLLOW)?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        set_birthtime_fields(object, 0, 0, false)?;
    }

    Ok(None)
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.lutimes0(JJJ)V",
    Between(JAVA_17, JAVA_21)
)]
pub async fn lutimes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modification_time = parameters.pop_long()?;
    let access_time = parameters.pop_long()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[cfg(not(any(target_os = "android", target_os = "illumos", target_os = "solaris")))]
        let times = [
            libc::timeval {
                tv_sec: platform_time_component(access_time / 1_000_000),
                tv_usec: platform_time_component(access_time % 1_000_000),
            },
            libc::timeval {
                tv_sec: platform_time_component(modification_time / 1_000_000),
                tv_usec: platform_time_component(modification_time % 1_000_000),
            },
        ];
        #[cfg(any(target_os = "android", target_os = "illumos", target_os = "solaris"))]
        let times = [
            libc::timespec {
                tv_sec: platform_time_component(access_time / 1_000_000),
                tv_nsec: platform_time_component((access_time % 1_000_000) * 1_000),
            },
            libc::timespec {
                tv_sec: platform_time_component(modification_time / 1_000_000),
                tv_nsec: platform_time_component((modification_time % 1_000_000) * 1_000),
            },
        ];
        #[expect(unsafe_code)]
        #[cfg(not(any(target_os = "android", target_os = "illumos", target_os = "solaris")))]
        // SAFETY: `c_path` is a valid CString and `times` is a valid 2-element `timeval` array.
        let result = unsafe { libc::lutimes(c_path.as_ptr(), times.as_ptr()) };
        #[expect(unsafe_code)]
        #[cfg(any(target_os = "android", target_os = "illumos", target_os = "solaris"))]
        // SAFETY: `c_path` is a valid CString and `times` is a valid 2-element `timespec` array.
        let result = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c_path.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (access_time, modification_time);
        Err(InternalError(
            "lutimes is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.stat0(JLsun/nio/fs/UnixFileAttributes;)V",
    LessThanOrEqual(JAVA_17)
)]
pub async fn stat_0_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    match stat_0_1(thread.clone(), parameters)? {
        Some(Value::Int(0)) => Ok(None),
        Some(Value::Int(errno)) => Err(throw_unix_exception(&thread, errno).await),
        _ => Err(InternalError("stat0: invalid result".to_string())),
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.stat0(JLsun/nio/fs/UnixFileAttributes;)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn stat_0_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attributes = parameters.pop()?;
    if attributes.is_null() {
        return Err(NullPointerException(Some("attributes is null".to_string())).into());
    }
    let path_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let path_bytes = read_native_path(&*vm, path_address)?;

    let metadata = match std::fs::metadata(path_from_bytes(&path_bytes)) {
        Ok(m) => m,
        Err(error) => {
            #[cfg(target_family = "wasm")]
            let errno = wasm_linux_errno(&error);
            #[cfg(not(target_family = "wasm"))]
            let errno = error.raw_os_error().unwrap_or(2);
            return Ok(Some(Value::Int(errno)));
        }
    };

    let mut guard = attributes.as_reference_mut()?;
    let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
        return Err(InternalError(
            "stat0: attributes is not an object".to_string(),
        ));
    };

    set_unix_metadata_fields(object, &metadata)?;

    // Birth time; macOS supports it, Linux may not
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        set_birthtime_fields(
            object,
            metadata.st_birthtime(),
            metadata.st_birthtime_nsec(),
            true,
        )?;
    }
    #[cfg(target_os = "linux")]
    {
        let path = to_cstring(&path_bytes)?;
        set_linux_birthtime_fields(object, libc::AT_FDCWD, &path, 0)?;
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        set_birthtime_fields(object, 0, 0, false)?;
    }

    Ok(Some(Value::Int(0)))
}

#[cfg(any(target_family = "unix", target_os = "wasi"))]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.stat1(J)I", Between(JAVA_11, JAVA_17))]
pub async fn stat_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let path_str = read_native_path(&*vm, path_address)?;

    let Ok(metadata) = std::fs::metadata(path_from_bytes(&path_str)) else {
        // OpenJDK's stat1(long) returns 0 on failure rather than throwing UnixException
        // (used by UnixFileSystemProvider.isDirectory / isRegularFile).
        return Ok(Some(Value::Int(0)));
    };

    #[cfg(target_family = "unix")]
    {
        #[expect(clippy::cast_possible_wrap)]
        let mode = metadata.mode() as i32;
        Ok(Some(Value::Int(mode)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        Ok(Some(Value::Int(portable_file_mode(&metadata))))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.statvfs0(JLsun/nio/fs/UnixFileStoreAttributes;)V",
    Any
)]
pub async fn statvfs_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attributes = parameters.pop()?;
    let path_address = parameters.pop_long()?;

    if attributes.is_null() {
        return Err(NullPointerException(Some("attributes is null".to_string())).into());
    }

    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        #[expect(unsafe_code)]
        // SAFETY: `libc::statvfs` is a plain C struct where an all-zero representation is valid.
        let mut buf: libc::statvfs = unsafe { std::mem::zeroed() };
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid CString and `buf` is a writable `libc::statvfs`.
        let result = unsafe { libc::statvfs(c_path.as_ptr(), std::ptr::from_mut(&mut buf)) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }

        let mut guard = attributes.as_reference_mut()?;
        let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
            return Err(InternalError(
                "statvfs0: attributes is not an object".to_string(),
            ));
        };

        #[expect(clippy::cast_possible_wrap)]
        {
            object.set_value("f_frsize", Value::Long(buf.f_frsize as i64))?;
        }
        #[cfg(target_os = "macos")]
        {
            object.set_value("f_blocks", Value::Long(i64::from(buf.f_blocks)))?;
            object.set_value("f_bfree", Value::Long(i64::from(buf.f_bfree)))?;
            object.set_value("f_bavail", Value::Long(i64::from(buf.f_bavail)))?;
        }
        #[cfg(not(target_os = "macos"))]
        #[expect(clippy::cast_possible_wrap)]
        {
            object.set_value("f_blocks", Value::Long(buf.f_blocks as i64))?;
            object.set_value("f_bfree", Value::Long(buf.f_bfree as i64))?;
            object.set_value("f_bavail", Value::Long(buf.f_bavail as i64))?;
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        Err(InternalError(
            "statvfs is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.utimes0(JJJ)V",
    LessThanOrEqual(JAVA_21)
)]
pub async fn utimes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let modification_time = parameters.pop_long()?;
    let access_time = parameters.pop_long()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        let times = [
            libc::timeval {
                tv_sec: platform_time_component(access_time / 1_000_000),
                tv_usec: platform_time_component(access_time % 1_000_000),
            },
            libc::timeval {
                tv_sec: platform_time_component(modification_time / 1_000_000),
                tv_usec: platform_time_component(modification_time % 1_000_000),
            },
        ];
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid CString and `times` is a valid 2-element `timeval` array.
        let result = unsafe { libc::utimes(c_path.as_ptr(), times.as_ptr()) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (access_time, modification_time);
        Err(InternalError(
            "utimes is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.utimensat0(IJJJI)V", Equal(JAVA_25))]
pub async fn utimensat_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_int()?;
    let modification_time = parameters.pop_long()?;
    let access_time = parameters.pop_long()?;
    let path_address = parameters.pop_long()?;
    let dfd = parameters.pop_int()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        let times = [
            libc::timespec {
                tv_sec: platform_time_component(access_time / 1_000_000_000),
                tv_nsec: platform_time_component(access_time % 1_000_000_000),
            },
            libc::timespec {
                tv_sec: platform_time_component(modification_time / 1_000_000_000),
                tv_nsec: platform_time_component(modification_time % 1_000_000_000),
            },
        ];
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid CString and `times` is a valid 2-element `timespec` array.
        let result = unsafe { libc::utimensat(dfd, c_path.as_ptr(), times.as_ptr(), flags) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(None)
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (dfd, access_time, modification_time, flags);
        Err(InternalError(
            "utimensat is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::super::helpers::write_cstring_to_native;
    use super::*;

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_access_0_0() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(path_addr);
        parameters.push_int(libc::F_OK);
        let result = access_0_0(thread, parameters).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_access_0_1_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = access_0_1(thread, Parameters::default());
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_access_0_1_existing_path() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        params.push_int(0);
        let result = access_0_1(thread, params)?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_access_0_1_nonexistent_path() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/nonexistent_path_test_abc123");
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        params.push_int(0);
        let result = access_0_1(thread, params)?;
        #[cfg(target_family = "unix")]
        let expected_errno = libc::ENOENT;
        #[cfg(not(target_family = "unix"))]
        let expected_errno = 2; // ENOENT
        assert_eq!(result, Some(Value::Int(expected_errno)));
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_chmod_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let temp_file = std::env::current_dir().unwrap().join("_test_chmod_0.tmp");
        std::fs::write(&temp_file, b"test").unwrap();
        let path_addr = write_cstring_to_native(&*vm, temp_file.to_str().unwrap());
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(path_addr);
        parameters.push_int(0o644);
        let result = chmod_0(thread, parameters).await?;
        assert_eq!(result, None);
        let _ = std::fs::remove_file(&temp_file);
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_chown_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let temp_file = std::env::current_dir().unwrap().join("_test_chown_0.tmp");
        std::fs::write(&temp_file, b"test").unwrap();
        #[expect(unsafe_code)]
        // SAFETY: `getuid` takes no arguments and cannot fail.
        let uid = unsafe { libc::getuid() };
        #[expect(unsafe_code)]
        // SAFETY: `getgid` takes no arguments and cannot fail.
        let gid = unsafe { libc::getgid() };
        let path_addr = write_cstring_to_native(&*vm, temp_file.to_str().unwrap());
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(path_addr);
        #[expect(clippy::cast_possible_wrap)]
        {
            parameters.push_int(uid as i32);
            parameters.push_int(gid as i32);
        }
        let result = chown_0(thread, parameters).await?;
        assert_eq!(result, None);
        let _ = std::fs::remove_file(&temp_file);
        Ok(())
    }

    #[tokio::test]
    async fn test_exists_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(path_addr);
        let result = exists_0(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_fchmod_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = fchmod(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fchmod_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fchmod_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn chmod_relative_to_a_renamed_directory_reports_the_os_result() -> Result<()> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        let (vm, thread) = crate::test::thread().await?;
        let root = tempfile::tempdir()?;
        let old = root.path().join("original");
        let current = root.path().join("current");
        std::fs::create_dir_all(&old)?;
        std::fs::write(old.join("notes"), b"text")?;
        let directory = std::fs::File::open(&old)?;
        std::fs::rename(old, &current)?;
        let arguments = |filename| {
            Parameters::new(vec![
                Value::Int(directory.as_raw_fd()),
                Value::Long(write_cstring_to_native(&*vm, filename)),
                Value::Int(0o640),
                Value::Int(0),
            ])
        };
        assert_eq!(fchmodat_0(thread.clone(), arguments("notes")).await?, None);
        assert_eq!(
            std::fs::metadata(current.join("notes"))?
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
        let error = fchmodat_0(thread, arguments("missing"))
            .await
            .expect_err("missing file");
        let ristretto_types::Error::Throwable(exception) = error else {
            panic!("expected UnixException, got {error}");
        };
        let exception = exception.as_object_ref()?;
        assert_eq!(exception.class().name(), "sun/nio/fs/UnixException");
        assert_eq!(exception.value("errno")?.as_i32()?, libc::ENOENT);
        Ok(())
    }

    #[tokio::test]
    async fn test_fchmodat_no_follow_supported_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fchmodat_no_follow_supported_0(thread, Parameters::default())?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_fchown_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = fchown(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fchown_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fchown_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fstat_default_params() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = fstat(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fstat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fstat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fstat_0_null_attributes() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let params = Parameters::new(vec![Value::Int(1), Value::Object(None)]);
        let result = fstat_0(thread, params).await;
        assert!(
            matches!(
                result,
                Err(ristretto_types::Error::JavaError(NullPointerException(_)))
            ),
            "expected NullPointerException, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fstatat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fstatat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fstatat_0_success() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let temp_file = tempfile::NamedTempFile::new()?;
        let path_addr =
            write_cstring_to_native(&*vm, temp_file.path().to_str().expect("temporary path"));
        let attributes = thread
            .object("sun.nio.fs.UnixFileAttributes", "", &[] as &[Value])
            .await?;
        let parameters = Parameters::new(vec![
            Value::Int(libc::AT_FDCWD),
            Value::Long(path_addr),
            Value::Int(0),
            attributes,
        ]);
        let result = fstatat_0(thread, parameters).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_futimens_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = futimens(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_futimens_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = futimens_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_futimes_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = futimes(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_futimes_0_default_params() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = futimes_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn timestamp_updates_propagate_pending_write_errors() -> Result<()> {
        use ristretto_types::handles::{FileHandle, FileModeFlags};
        use std::os::fd::AsRawFd;

        let (vm, thread) = crate::test::thread().await?;
        let temp = tempfile::NamedTempFile::new()?;
        let original = temp.as_file().metadata()?.modified()?;
        // A read-only descriptor registered for writing produces a deferred EBADF
        // while the raw timestamp syscalls would still succeed for the owner.
        for nanos in [false, true] {
            let file = tokio::fs::File::open(temp.path()).await?;
            let fd = file.as_raw_fd();
            let handles = vm.file_handles();
            handles
                .insert(
                    i64::from(fd),
                    FileHandle {
                        file,
                        append: false,
                        mode: FileModeFlags::READ_WRITE,
                    },
                )
                .await?;
            assert_eq!(managed_files::write(&*vm, i64::from(fd), b"x").await?, 1);
            let args = Parameters::new(vec![Value::Int(fd), Value::Long(0), Value::Long(0)]);
            let result = if nanos {
                futimens_0(thread.clone(), args).await
            } else {
                futimes_0(thread.clone(), args).await
            };
            managed_files::close(handles, i64::from(fd)).await;
            let Err(ristretto_types::Error::Throwable(exception)) = result else {
                panic!("expected UnixException, got {result:?}");
            };
            let exception = exception.as_object_ref()?;
            assert_eq!(exception.class().name(), "sun/nio/fs/UnixException");
            assert_eq!(exception.value("errno")?.as_i32()?, libc::EBADF);
            assert_eq!(temp.as_file().metadata()?.modified()?, original);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_time_updates_success() -> Result<()> {
        use std::os::fd::AsRawFd;

        let (vm, thread) = crate::test::thread().await?;
        let temp_file = tempfile::NamedTempFile::new()?;
        let path_addr =
            write_cstring_to_native(&*vm, temp_file.path().to_str().expect("temporary path"));
        let access_micros = 1_700_000_000_123_456;
        let modification_micros = 1_700_000_001_654_321;

        let parameters = Parameters::new(vec![
            Value::Int(temp_file.as_file().as_raw_fd()),
            Value::Long(access_micros),
            Value::Long(modification_micros),
        ]);
        assert_eq!(futimes_0(thread.clone(), parameters).await?, None);

        let parameters = Parameters::new(vec![
            Value::Long(path_addr),
            Value::Long(access_micros),
            Value::Long(modification_micros),
        ]);
        assert_eq!(lutimes_0(thread.clone(), parameters).await?, None);

        let parameters = Parameters::new(vec![
            Value::Long(path_addr),
            Value::Long(access_micros),
            Value::Long(modification_micros),
        ]);
        assert_eq!(utimes_0(thread.clone(), parameters).await?, None);

        let parameters = Parameters::new(vec![
            Value::Int(libc::AT_FDCWD),
            Value::Long(path_addr),
            Value::Long(access_micros * 1_000),
            Value::Long(modification_micros * 1_000),
            Value::Int(0),
        ]);
        assert_eq!(utimensat_0(thread, parameters).await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_lchown_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = lchown_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_lstat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = lstat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_lstat_0_success() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let temp_file = std::env::current_dir().unwrap().join("_test_lstat_0.tmp");
        std::fs::write(&temp_file, b"lstat test").unwrap();

        let path_addr = write_cstring_to_native(&*vm, temp_file.to_str().unwrap());
        let attrs = thread
            .object("sun.nio.fs.UnixFileAttributes", "", &[] as &[Value])
            .await?;
        let params = Parameters::new(vec![Value::Long(path_addr), attrs]);
        let result = lstat_0(thread, params).await?;
        assert_eq!(result, None);

        let _ = std::fs::remove_file(&temp_file);
        Ok(())
    }

    #[tokio::test]
    async fn test_lutimes_0_default_params() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = lutimes_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_stat_0_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let unix_file_attributes = thread
            .object("sun.nio.fs.UnixFileAttributes", "", &[] as &[Value])
            .await?;
        let parameters = Parameters::new(vec![Value::Long(0), unix_file_attributes]);
        let result = stat_0_0(thread, parameters).await;
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_stat_0_1() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let unix_file_attributes = thread
            .object("sun.nio.fs.UnixFileAttributes", "", &[] as &[Value])
            .await?;
        let parameters = Parameters::new(vec![Value::Long(0), unix_file_attributes]);
        let result = stat_0_1(thread, parameters);
        assert!(result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_stat_1_default_params() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = stat_1(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_stat_1_success() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        let result = stat_1(thread, params).await?;
        let Some(Value::Int(mode)) = result else {
            panic!("expected Int mode from stat_1")
        };
        // Root directory should have S_IFDIR bit set (0o40000)
        assert_ne!(
            mode & 0o40000,
            0,
            "expected directory mode bit, got {mode:#o}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_statvfs_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = statvfs_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_utimes_0_default_params() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = utimes_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_utimensat_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = utimensat_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_attributes_success_and_error_paths() -> Result<()> {
        use std::os::fd::AsRawFd;

        let (vm, thread) = crate::test::thread().await?;
        let temp = tempfile::NamedTempFile::new()?;
        let path_str = temp.path().to_str().expect("temp path");
        let path_addr = write_cstring_to_native(&*vm, path_str);
        let missing_addr = write_cstring_to_native(&*vm, "/nonexistent_attr_test_file_xyz");
        let attrs = thread
            .object("sun.nio.fs.UnixFileAttributes", "", &[] as &[Value])
            .await?;

        // access_0_0 ENOENT, chmod_0 ENOENT, chown_0 ENOENT
        assert!(
            access_0_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), Value::Int(libc::F_OK)]),
            )
            .await
            .is_err()
        );
        assert!(
            chmod_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), Value::Int(0o644)]),
            )
            .await
            .is_err()
        );
        assert!(
            chown_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(missing_addr),
                    Value::Int(-1),
                    Value::Int(-1)
                ]),
            )
            .await
            .is_err()
        );

        // fchmod / fchmod_0 / fchown / fchown_0 (ok + EBADF)
        let raw_fd = temp.as_file().as_raw_fd();
        fchmod(
            thread.clone(),
            Parameters::new(vec![Value::Int(raw_fd), Value::Int(0o644)]),
        )
        .await?;
        assert!(
            fchmod_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::Int(0o644)]),
            )
            .await
            .is_err()
        );
        fchown(
            thread.clone(),
            Parameters::new(vec![Value::Int(raw_fd), Value::Int(-1), Value::Int(-1)]),
        )
        .await?;
        assert!(
            fchown_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::Int(-1), Value::Int(-1)]),
            )
            .await
            .is_err()
        );

        // fstat / fstat_0 (ok via managed file + EBADF)
        let managed_file = tokio::fs::File::open(temp.path()).await?;
        let mfd = managed_file.as_raw_fd();
        vm.file_handles()
            .insert(
                i64::from(mfd),
                ristretto_types::handles::FileHandle::from((managed_file, false)),
            )
            .await?;
        fstat(
            thread.clone(),
            Parameters::new(vec![Value::Int(mfd), attrs.clone()]),
        )
        .await?;
        managed_files::close(vm.file_handles(), i64::from(mfd)).await;
        assert!(
            fstat_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(99999), attrs.clone()]),
            )
            .await
            .is_err()
        );

        // fstatat_0 (null + ENOENT)
        assert!(
            fstatat_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(path_addr),
                    Value::Int(0),
                    Value::Object(None),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            fstatat_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(missing_addr),
                    Value::Int(0),
                    attrs.clone(),
                ]),
            )
            .await
            .is_err()
        );

        // futimens / futimes (ok + EBADF)
        futimens(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(raw_fd),
                Value::Long(1_700_000_000_000_000_000),
                Value::Long(1_700_000_000_000_000_000),
            ]),
        )
        .await?;
        assert!(
            futimens_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::Long(0), Value::Long(0)]),
            )
            .await
            .is_err()
        );
        futimes(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(raw_fd),
                Value::Long(1_700_000_000_000_000),
                Value::Long(1_700_000_000_000_000),
            ]),
        )
        .await?;
        assert!(
            futimes_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(-1), Value::Long(0), Value::Long(0)]),
            )
            .await
            .is_err()
        );

        // lchown_0 (ok + ENOENT), lstat_0 (null + ENOENT), lutimes_0 (ENOENT)
        lchown_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(path_addr), Value::Int(-1), Value::Int(-1)]),
        )
        .await?;
        assert!(
            lchown_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(missing_addr),
                    Value::Int(-1),
                    Value::Int(-1),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            lstat_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(path_addr), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            lstat_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), attrs.clone()]),
            )
            .await
            .is_err()
        );
        assert!(
            lutimes_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(missing_addr),
                    Value::Long(0),
                    Value::Long(0)
                ]),
            )
            .await
            .is_err()
        );

        // stat_0_0 & stat_0_1 (ok + ENOENT + null), stat_1 (ENOENT -> 0)
        stat_0_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(path_addr), attrs.clone()]),
        )
        .await?;
        assert!(
            stat_0_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), attrs.clone()]),
            )
            .await
            .is_err()
        );
        assert_eq!(
            stat_0_1(
                thread.clone(),
                Parameters::new(vec![Value::Long(path_addr), attrs.clone()]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            stat_0_1(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), attrs]),
            )?,
            Some(Value::Int(libc::ENOENT))
        );
        assert!(
            stat_0_1(
                thread.clone(),
                Parameters::new(vec![Value::Long(path_addr), Value::Object(None)]),
            )
            .is_err()
        );
        assert_eq!(
            stat_1(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr)])
            )
            .await?,
            Some(Value::Int(0))
        );

        // statvfs_0 (ok + ENOENT + null), utimes_0 (ENOENT), utimensat_0 (ENOENT)
        let store_attrs = thread
            .object("sun.nio.fs.UnixFileStoreAttributes", "", &[] as &[Value])
            .await?;
        statvfs_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(path_addr), store_attrs.clone()]),
        )
        .await?;
        assert!(
            statvfs_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(missing_addr), store_attrs]),
            )
            .await
            .is_err()
        );
        assert!(
            statvfs_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(path_addr), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            utimes_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(missing_addr),
                    Value::Long(0),
                    Value::Long(0)
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            utimensat_0(
                thread,
                Parameters::new(vec![
                    Value::Int(libc::AT_FDCWD),
                    Value::Long(missing_addr),
                    Value::Long(0),
                    Value::Long(0),
                    Value::Int(0),
                ]),
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
