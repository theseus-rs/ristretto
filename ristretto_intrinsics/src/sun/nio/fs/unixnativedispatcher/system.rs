use super::super::common::throw_unix_exception;
#[cfg(target_family = "unix")]
use super::SupportsFlags;
#[cfg(target_os = "linux")]
use super::helpers::linux_statx_supported;
#[cfg(target_family = "unix")]
use super::helpers::{
    clear_errno, last_errno, platform_signed_to_i64, read_native_path, to_cstring,
};
use ristretto_classfile::VersionSpecification::Any;
#[cfg(target_family = "unix")]
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
#[cfg(target_family = "unix")]
use ristretto_classfile::{JAVA_11, JAVA_24};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
#[cfg(target_family = "unix")]
use std::ffi::CString;
#[cfg(target_family = "unix")]
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;

#[cfg(target_family = "unix")]
fn lookup_group_by_gid(gid: libc::gid_t) -> std::result::Result<Option<Vec<u8>>, i32> {
    let mut size = 1024usize;
    loop {
        #[expect(unsafe_code)]
        // SAFETY: `libc::group` is a plain C struct where an all-zero representation is valid.
        let mut group: libc::group = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; size];
        #[expect(unsafe_code)]
        // SAFETY: `group`, `buffer` (with its length), and `result` are valid writable pointers.
        let status = unsafe {
            libc::getgrgid_r(
                gid,
                &raw mut group,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut result,
            )
        };
        if status == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        if status != 0 {
            return Err(status);
        }
        if result.is_null() {
            return Ok(None);
        }
        #[expect(unsafe_code)]
        // SAFETY: `getgrgid_r` succeeded with non-null `result`, so `group.gr_name` is a valid
        // NUL-terminated C string backed by `buffer`.
        let name = unsafe { std::ffi::CStr::from_ptr(group.gr_name) }
            .to_bytes()
            .to_vec();
        return Ok(Some(name));
    }
}

#[cfg(target_family = "unix")]
fn lookup_group_by_name(name: &CString) -> std::result::Result<Option<libc::gid_t>, i32> {
    let mut size = 1024usize;
    loop {
        #[expect(unsafe_code)]
        // SAFETY: `libc::group` is a plain C struct where an all-zero representation is valid.
        let mut group: libc::group = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; size];
        #[expect(unsafe_code)]
        // SAFETY: `name` is a valid CString and `group`, `buffer`, and `result` are valid outputs.
        let status = unsafe {
            libc::getgrnam_r(
                name.as_ptr(),
                &raw mut group,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut result,
            )
        };
        if status == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        if status != 0 {
            return Err(status);
        }
        return Ok((!result.is_null()).then_some(group.gr_gid));
    }
}

#[cfg(target_family = "unix")]
fn lookup_user_by_uid(uid: libc::uid_t) -> std::result::Result<Option<Vec<u8>>, i32> {
    let mut size = 1024usize;
    loop {
        #[expect(unsafe_code)]
        // SAFETY: `libc::passwd` is a plain C struct where an all-zero representation is valid.
        let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; size];
        #[expect(unsafe_code)]
        // SAFETY: `passwd`, `buffer` (with its length), and `result` are valid writable pointers.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                &raw mut passwd,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut result,
            )
        };
        if status == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        if status != 0 {
            return Err(status);
        }
        if result.is_null() {
            return Ok(None);
        }
        #[expect(unsafe_code)]
        // SAFETY: `getpwuid_r` succeeded with non-null `result`, so `passwd.pw_name` is a valid
        // NUL-terminated C string backed by `buffer`.
        let name = unsafe { std::ffi::CStr::from_ptr(passwd.pw_name) }
            .to_bytes()
            .to_vec();
        return Ok(Some(name));
    }
}

#[cfg(target_family = "unix")]
fn lookup_user_by_name(name: &CString) -> std::result::Result<Option<libc::uid_t>, i32> {
    let mut size = 1024usize;
    loop {
        #[expect(unsafe_code)]
        // SAFETY: `libc::passwd` is a plain C struct where an all-zero representation is valid.
        let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result = std::ptr::null_mut();
        let mut buffer = vec![0u8; size];
        #[expect(unsafe_code)]
        // SAFETY: `name` is a valid CString and `passwd`, `buffer`, and `result` are valid outputs.
        let status = unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                &raw mut passwd,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut result,
            )
        };
        if status == libc::ERANGE && size < 1024 * 1024 {
            size *= 2;
            continue;
        }
        if status != 0 {
            return Err(status);
        }
        return Ok((!result.is_null()).then_some(passwd.pw_uid));
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.fpathconf(II)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn fpathconf<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name = parameters.pop_int()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        clear_errno();
        #[expect(unsafe_code)]
        // SAFETY: `fpathconf` takes only scalar arguments and reports errors via `-1` and errno.
        let result = unsafe { libc::fpathconf(fd, name) };
        if result == -1 {
            let errno = last_errno();
            if errno != 0 {
                return Err(throw_unix_exception(&thread, errno).await);
            }
        }
        Ok(Some(Value::Long(platform_signed_to_i64(result))))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = (fd, name);
        Err(InternalError(
            "fpathconf is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.getcwd()[B", Any)]
pub async fn getcwd<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let current_dir_path = match std::env::current_dir() {
        Ok(path) => path,
        Err(error) => {
            return Err(throw_unix_exception(&thread, error.raw_os_error().unwrap_or(5)).await);
        }
    };
    #[cfg(target_family = "unix")]
    let current_dir_bytes = current_dir_path.as_os_str().as_bytes();
    #[cfg(not(target_family = "unix"))]
    let current_dir_owned = current_dir_path.to_string_lossy().into_owned().into_bytes();
    #[cfg(not(target_family = "unix"))]
    let current_dir_bytes = current_dir_owned.as_slice();
    let current_dir: &[i8] = zerocopy::transmute_ref!(current_dir_bytes);
    let current_dir_bytes = Value::try_new_object_async(
        thread.vm()?.garbage_collector(),
        Reference::from(current_dir.to_vec()),
    )
    .await?;
    Ok(Some(current_dir_bytes))
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.getgrgid(I)[B", Any)]
pub async fn getgrgid<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gid = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        let name_bytes = match lookup_group_by_gid(gid.cast_unsigned()) {
            Ok(Some(name)) => name,
            Ok(None) => return Ok(Some(Value::Object(None))),
            Err(errno) => return Err(throw_unix_exception(&thread, errno).await),
        };
        let name_i8: &[i8] = zerocopy::transmute_ref!(name_bytes.as_slice());
        let vm = thread.vm()?;
        Ok(Some(
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(name_i8.to_vec()))
                .await?,
        ))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = gid;
        Err(InternalError(
            "getgrgid is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.getgrnam0(J)I", Any)]
pub async fn getgrnam_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let name_str = read_native_path(&*vm, name_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_name = to_cstring(&name_str)?;
        let gid = match lookup_group_by_name(&c_name) {
            Ok(Some(gid)) => gid,
            Ok(None) => return Err(throw_unix_exception(&thread, 0).await),
            Err(errno) => return Err(throw_unix_exception(&thread, errno).await),
        };
        #[expect(clippy::cast_possible_wrap)]
        let gid = gid as i32;
        Ok(Some(Value::Int(gid)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        Err(InternalError(
            "getgrnam is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.getpwnam0(J)I", Any)]
pub async fn getpwnam_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let name_str = read_native_path(&*vm, name_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_name = to_cstring(&name_str)?;
        let uid = match lookup_user_by_name(&c_name) {
            Ok(Some(uid)) => uid,
            Ok(None) => return Err(throw_unix_exception(&thread, 0).await),
            Err(errno) => return Err(throw_unix_exception(&thread, errno).await),
        };
        #[expect(clippy::cast_possible_wrap)]
        let uid = uid as i32;
        Ok(Some(Value::Int(uid)))
    }
    #[cfg(not(target_family = "unix"))]
    {
        Err(InternalError(
            "getpwnam is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.getpwuid(I)[B", Any)]
pub async fn getpwuid<T: Thread + 'static>(
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let uid = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    {
        let name_bytes = match lookup_user_by_uid(uid.cast_unsigned()) {
            Ok(Some(name)) => name,
            Ok(None) => return Ok(Some(Value::Object(None))),
            Err(errno) => return Err(throw_unix_exception(&thread, errno).await),
        };
        let name_i8: &[i8] = zerocopy::transmute_ref!(name_bytes.as_slice());
        let vm = thread.vm()?;
        Ok(Some(
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(name_i8.to_vec()))
                .await?,
        ))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = uid;
        Err(InternalError(
            "getpwuid is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(target_family = "unix")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.init()I", Any)]
pub fn init<T: Thread + 'static>(thread: Arc<T>, _parameters: Parameters) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if vm.java_class_file_version() >= &JAVA_24 {
        // JDK 24 removed the futimes/futimens/lutimes capability bits and reassigned
        // bit 3 to extended attributes.
        let capabilities = SupportsFlags::OPENAT.bits() | (1 << 3);
        #[cfg(target_os = "linux")]
        let capabilities = if linux_statx_supported() {
            capabilities | SupportsFlags::BIRTHTIME.bits()
        } else {
            capabilities
        };
        #[cfg(target_os = "macos")]
        let capabilities = capabilities | SupportsFlags::BIRTHTIME.bits();
        return Ok(Some(Value::Int(capabilities)));
    }

    let mut capabilities = SupportsFlags::FUTIMENS | SupportsFlags::XATTR;
    // Before JDK 24 the openat probe also required futimesat, which macOS lacks.
    #[cfg(not(target_os = "macos"))]
    {
        capabilities |= SupportsFlags::OPENAT;
    }

    #[cfg(target_os = "macos")]
    {
        capabilities |= SupportsFlags::FUTIMES;
        capabilities |= SupportsFlags::LUTIMES;
        capabilities |= SupportsFlags::BIRTHTIME;
    }

    #[cfg(target_os = "linux")]
    {
        capabilities |= SupportsFlags::FUTIMES;
        capabilities |= SupportsFlags::LUTIMES;
    }

    Ok(Some(Value::Int(capabilities.bits())))
}

#[cfg(target_family = "wasm")]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.init()I", Any)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // WASI does not expose the openat, timestamp, birthtime, or xattr syscall families.
    Ok(Some(Value::Int(0)))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/nio/fs/UnixNativeDispatcher.pathconf0(JI)J",
    LessThanOrEqual(JAVA_11)
)]
pub async fn pathconf_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[cfg_attr(not(target_family = "unix"), expect(unused_variables))]
    let path_str = read_native_path(&*vm, path_address)?;

    #[cfg(target_family = "unix")]
    {
        let c_path = to_cstring(&path_str)?;
        clear_errno();
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString.
        let result = unsafe { libc::pathconf(c_path.as_ptr(), name) };
        if result == -1 {
            let errno = last_errno();
            if errno != 0 {
                return Err(throw_unix_exception(&thread, errno).await);
            }
        }
        Ok(Some(Value::Long(platform_signed_to_i64(result))))
    }
    #[cfg(not(target_family = "unix"))]
    {
        let _ = name;
        Err(InternalError(
            "pathconf is not supported on this platform".to_string(),
        ))
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[intrinsic_method("sun/nio/fs/UnixNativeDispatcher.strerror(I)[B", Any)]
pub async fn strerror<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let errno = parameters.pop_int()?;

    #[cfg(target_family = "unix")]
    let msg_bytes = {
        #[expect(unsafe_code)]
        // SAFETY: `strerror` takes only an integer error number and returns a C string or null.
        let pointer = unsafe { libc::strerror(errno) };
        if pointer.is_null() {
            Vec::new()
        } else {
            #[expect(unsafe_code)]
            // SAFETY: `strerror` returned a non-null pointer to a NUL-terminated C string.
            unsafe {
                std::ffi::CStr::from_ptr(pointer).to_bytes().to_vec()
            }
        }
    };
    #[cfg(not(target_family = "unix"))]
    let msg_bytes = std::io::Error::from_raw_os_error(errno)
        .to_string()
        .into_bytes();
    let vm = thread.vm()?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), Reference::from(msg_bytes)).await?,
    ))
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::super::helpers::write_cstring_to_native;
    use super::*;
    use ristretto_types::Error::InternalError;
    use zerocopy::transmute_ref;

    #[tokio::test]
    async fn test_fpathconf_default_params() {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let result = fpathconf(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    async fn test_fpathconf_success() -> Result<()> {
        use std::os::fd::AsRawFd;

        let (_vm, thread) = crate::test::java11_thread().await?;
        let directory = std::fs::File::open(".")?;
        let parameters = Parameters::new(vec![
            Value::Int(directory.as_raw_fd()),
            Value::Int(libc::_PC_NAME_MAX),
        ]);
        let result = fpathconf(thread, parameters).await?;
        assert!(matches!(result, Some(Value::Long(value)) if value > 0));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_fpathconf_clears_stale_errno() -> Result<()> {
        use std::os::fd::AsRawFd;

        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let directory = std::fs::File::open(".")?;
        #[expect(unsafe_code)]
        // SAFETY: `__errno_location` returns a valid pointer to the current thread's `errno`.
        unsafe {
            *libc::__errno_location() = libc::EIO;
        }
        let mut parameters = Parameters::default();
        parameters.push_int(directory.as_raw_fd());
        parameters.push_int(libc::_PC_ASYNC_IO);
        let result = fpathconf(thread, parameters).await?;
        assert_eq!(result, Some(Value::Long(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_getcwd() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = getcwd(thread, Parameters::default()).await?;
        let bytes = result.expect("cwd");
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        let cwd = String::from_utf8_lossy(bytes);
        let current_dir_path =
            std::env::current_dir().map_err(|error| InternalError(format!("getcwd: {error}")))?;
        let expected = current_dir_path.to_string_lossy();
        assert_eq!(cwd, expected);
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_getgrgid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        #[expect(unsafe_code)]
        // SAFETY: `getgid` takes no arguments and cannot fail.
        let gid = unsafe { libc::getgid() };
        let mut parameters = Parameters::new(vec![]);
        #[expect(clippy::cast_possible_wrap)]
        parameters.push_int(gid as i32);
        let result = getgrgid(thread, parameters).await?;
        let value = result.expect("expected group name");
        let bytes = value.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        let name = String::from_utf8_lossy(bytes);
        assert!(!name.is_empty(), "group name should be non-empty");
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_getgrnam_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        // "wheel" exists on macOS; fall back to "staff" if needed
        let name_addr = write_cstring_to_native(&*vm, "wheel");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(name_addr);
        let result = getgrnam_0(thread.clone(), parameters).await;
        if let Ok(Some(Value::Int(gid))) = result {
            assert!(gid >= 0, "gid should be non-negative");
        } else {
            // Try "staff" as fallback
            let name_addr2 = write_cstring_to_native(&*vm, "staff");
            let mut params2 = Parameters::new(vec![]);
            params2.push_long(name_addr2);
            let result2 = getgrnam_0(thread, params2).await?;
            assert!(matches!(result2, Some(Value::Int(_))), "expected gid Int");
        }
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_getpwnam_0() -> Result<()> {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let name_addr = write_cstring_to_native(&*vm, "root");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_long(name_addr);
        let result = getpwnam_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Int(0))); // root uid is 0
        Ok(())
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_getpwuid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_int(0); // root
        let result = getpwuid(thread, parameters).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::java25_thread().await?;
        let bits = init(thread, Parameters::default())?
            .expect("capabilities")
            .as_i32()?;
        let flags = SupportsFlags::from_bits_truncate(bits);
        assert!(flags.contains(SupportsFlags::OPENAT));
        assert_ne!(bits & (1 << 3), 0, "extended attributes on JDK 25");
        Ok(())
    }

    #[tokio::test]
    async fn java11_directory_stream_capabilities() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let bits = init(thread, Parameters::default())?
            .expect("capabilities")
            .as_i32()?;
        let flags = SupportsFlags::from_bits_truncate(bits);
        assert_eq!(
            flags.contains(SupportsFlags::OPENAT),
            !cfg!(target_os = "macos")
        );
        assert!(flags.contains(SupportsFlags::FUTIMENS));
        Ok(())
    }

    #[tokio::test]
    async fn test_pathconf_0_default_params() {
        let (_vm, thread) = crate::test::java11_thread().await.expect("thread");
        let result = pathconf_0(thread, Parameters::default()).await;
        assert!(
            matches!(result, Err(ristretto_types::Error::ParametersUnderflow)),
            "expected ParametersUnderflow, got {result:?}"
        );
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_pathconf_0_success() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut params = Parameters::new(vec![]);
        params.push_long(path_addr);
        params.push_int(libc::_PC_NAME_MAX);
        let result = pathconf_0(thread, params).await?;
        let Some(Value::Long(value)) = result else {
            panic!("expected Long from pathconf_0")
        };
        assert!(value > 0, "NAME_MAX should be positive, got {value}");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_pathconf_0_clears_stale_errno() -> Result<()> {
        let (vm, thread) = crate::test::java11_thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, ".");
        #[expect(unsafe_code)]
        // SAFETY: `__errno_location` returns a valid pointer to the current thread's `errno`.
        unsafe {
            *libc::__errno_location() = libc::EIO;
        }
        let mut parameters = Parameters::default();
        parameters.push_long(path_addr);
        parameters.push_int(libc::_PC_ASYNC_IO);
        let result = pathconf_0(thread, parameters).await?;
        assert_eq!(result, Some(Value::Long(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_strerror() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut parameters = Parameters::new(vec![]);
        parameters.push_int(2); // ENOENT
        let result = strerror(thread, parameters).await?;
        let bytes = result.expect("strerror result");
        let bytes = bytes.as_byte_vec_ref()?;
        let bytes: &[u8] = transmute_ref!(&*bytes);
        let msg = String::from_utf8_lossy(bytes);
        assert!(!msg.is_empty());
        Ok(())
    }
}
