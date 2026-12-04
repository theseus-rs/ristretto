#[cfg(target_os = "macos")]
use portable_atomic::AtomicI64;
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
#[cfg(target_os = "macos")]
use std::collections::HashMap;
#[cfg(target_os = "macos")]
use std::ffi::CString;
#[cfg(target_os = "macos")]
use std::mem::size_of;
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::sync::Mutex;
use std::sync::atomic::Ordering;

#[cfg(target_os = "macos")]
fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(5)
}

use super::common::throw_unix_exception;

#[cfg(target_os = "macos")]
fn to_cstring(path: &[u8]) -> Result<CString> {
    CString::new(path).map_err(|e| InternalError(format!("Invalid path (contains null byte): {e}")))
}

fn read_native_path<V: VM>(vm: &V, address: i64) -> Result<Vec<u8>> {
    vm.native_memory()
        .try_read_cstring(address)
        .ok_or_else(|| InternalError(format!("Invalid native path address: {address}")))
}

/// State for iterating mount entries from `getfsstat`/`fsstat_entry`/`endfsstat`.
#[cfg(target_os = "macos")]
struct FsstatIterator {
    entries: Vec<libc::statfs>,
    index: usize,
}

#[cfg(target_os = "macos")]
struct BsdNativeState {
    next_handle: AtomicI64,
    fsstat: Mutex<HashMap<i64, FsstatIterator>>,
}

#[cfg(target_os = "macos")]
impl BsdNativeState {
    fn new() -> Self {
        Self {
            next_handle: AtomicI64::new(0x6200_0000_0000_0000),
            fsstat: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, iterator: FsstatIterator) -> Result<i64> {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.fsstat
            .lock()
            .map_err(|_| InternalError("fsstat iterator lock poisoned".to_string()))?
            .insert(handle, iterator);
        Ok(handle)
    }
}

#[cfg(target_os = "macos")]
fn bsd_state<V: VM + ?Sized>(vm: &V) -> Result<Arc<BsdNativeState>> {
    vm.resource_manager().get_or_init(BsdNativeState::new)
}

#[cfg(target_os = "macos")]
#[expect(unsafe_code)]
unsafe extern "C" {
    fn clonefile(
        src: *const libc::c_char,
        dst: *const libc::c_char,
        flags: libc::c_int,
    ) -> libc::c_int;
}

/// Attribute list structure for setattrlist/fsetattrlist on macOS.
#[cfg(target_os = "macos")]
#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

#[cfg(target_os = "macos")]
const ATTR_BIT_MAP_COUNT: u16 = 5;
#[cfg(target_os = "macos")]
const ATTR_CMN_MODTIME: u32 = libc::ATTR_CMN_MODTIME;
#[cfg(target_os = "macos")]
const ATTR_CMN_ACCTIME: u32 = libc::ATTR_CMN_ACCTIME;
#[cfg(target_os = "macos")]
const ATTR_CMN_CRTIME: u32 = libc::ATTR_CMN_CRTIME;

#[cfg(target_os = "macos")]
#[expect(unsafe_code)]
unsafe extern "C" {
    fn setattrlist(
        path: *const libc::c_char,
        attr_list: *mut libc::c_void,
        attr_buf: *mut libc::c_void,
        attr_buf_size: libc::size_t,
        options: libc::c_ulong,
    ) -> libc::c_int;

    fn fsetattrlist(
        fd: libc::c_int,
        attr_list: *mut libc::c_void,
        attr_buf: *mut libc::c_void,
        attr_buf_size: libc::size_t,
        options: libc::c_ulong,
    ) -> libc::c_int;
}

#[intrinsic_method(
    "sun/nio/fs/BsdNativeDispatcher.clonefile0(JJI)I",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn clonefile_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_int()?;
    let dst_address = parameters.pop_long()?;
    let src_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let src_path = read_native_path(&*vm, src_address)?;
    let dst_path = read_native_path(&*vm, dst_address)?;

    #[cfg(target_os = "macos")]
    {
        let c_src = to_cstring(&src_path)?;
        let c_dst = to_cstring(&dst_path)?;
        #[expect(unsafe_code)]
        // SAFETY: `c_src` and `c_dst` are valid NUL-terminated CStrings.
        let result = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), flags) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        Ok(Some(Value::Int(0)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Fallback: use std::fs::copy as an approximation of clonefile
        let _ = flags;
        if let Err(e) = std::fs::copy(&src_path, &dst_path) {
            let errno = e.raw_os_error().unwrap_or(5);
            return Err(throw_unix_exception(&thread, errno).await);
        }
        Ok(Some(Value::Int(0)))
    }
}

#[intrinsic_method("sun/nio/fs/BsdNativeDispatcher.endfsstat(J)V", Any)]
pub fn endfsstat<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;

    #[cfg(target_os = "macos")]
    {
        if handle != 0 {
            let vm = thread.vm()?;
            bsd_state(&*vm)?
                .fsstat
                .lock()
                .map_err(|_| InternalError("fsstat iterator lock poisoned".to_string()))?
                .remove(&handle);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = handle;
    }

    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/BsdNativeDispatcher.fsetattrlist0(IIJJJJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
#[cfg_attr(not(target_os = "macos"), expect(clippy::needless_pass_by_value))]
pub async fn fsetattrlist_0<T: Thread + 'static>(
    #[cfg_attr(not(target_os = "macos"), expect(unused_variables))] thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let options = parameters.pop_long()?;
    let crtime = parameters.pop_long()?;
    let acctime = parameters.pop_long()?;
    let modtime = parameters.pop_long()?;
    let commonattr = parameters.pop_int()?;
    let fd = parameters.pop_int()?;

    #[cfg(target_os = "macos")]
    {
        if let Err(errno) = set_attrlist_by_fd(fd, commonattr, modtime, acctime, crtime, options) {
            return Err(throw_unix_exception(&thread, errno).await);
        }
        Ok(None)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (fd, commonattr, modtime, acctime, crtime, options);
        Err(InternalError(
            "fsetattrlist0 is not supported on this platform".to_string(),
        ))
    }
}

#[intrinsic_method(
    "sun/nio/fs/BsdNativeDispatcher.fsstatEntry(JLsun/nio/fs/UnixMountEntry;)I",
    Any
)]
pub async fn fsstat_entry<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mount_entry = parameters.pop()?;
    let handle = parameters.pop_long()?;

    #[cfg(target_os = "macos")]
    {
        if handle == 0 {
            return Ok(Some(Value::Int(-1)));
        }

        let vm = thread.vm()?;
        let state = bsd_state(&*vm)?;
        let (mntonname, mntfromname, fstypename, options) = {
            let mut iterators = state
                .fsstat
                .lock()
                .map_err(|_| InternalError("fsstat iterator lock poisoned".to_string()))?;
            let Some(state) = iterators.get_mut(&handle) else {
                return Ok(Some(Value::Int(-1)));
            };
            if state.index >= state.entries.len() {
                return Ok(Some(Value::Int(-1)));
            }

            let Some(entry) = state.entries.get(state.index) else {
                return Ok(Some(Value::Int(-1)));
            };
            state.index += 1;

            // Extract mount point name, device name, and fs type from statfs
            #[expect(unsafe_code)]
            // SAFETY: `entry.f_mntonname` from `getmntinfo` is a NUL-terminated C string.
            let mntonname = unsafe {
                std::ffi::CStr::from_ptr(entry.f_mntonname.as_ptr())
                    .to_bytes()
                    .to_vec()
            };
            #[expect(unsafe_code)]
            // SAFETY: `entry.f_mntfromname` from `getmntinfo` is a NUL-terminated C string.
            let mntfromname = unsafe {
                std::ffi::CStr::from_ptr(entry.f_mntfromname.as_ptr())
                    .to_bytes()
                    .to_vec()
            };
            #[expect(unsafe_code)]
            // SAFETY: `entry.f_fstypename` from `getmntinfo` is a NUL-terminated C string.
            let fstypename = unsafe {
                std::ffi::CStr::from_ptr(entry.f_fstypename.as_ptr())
                    .to_bytes()
                    .to_vec()
            };
            let options = if entry.f_flags & libc::MNT_RDONLY.cast_unsigned() != 0 {
                b"ro".to_vec()
            } else {
                Vec::new()
            };
            (mntonname, mntfromname, fstypename, options)
        };

        if !mount_entry.is_null() {
            let gc = vm.garbage_collector();
            let values = [
                (
                    "name",
                    Value::try_new_object_async(gc, Reference::from(mntfromname)).await?,
                ),
                (
                    "dir",
                    Value::try_new_object_async(gc, Reference::from(mntonname)).await?,
                ),
                (
                    "fstype",
                    Value::try_new_object_async(gc, Reference::from(fstypename)).await?,
                ),
                (
                    "opts",
                    Value::try_new_object_async(gc, Reference::from(options)).await?,
                ),
            ];
            let mut guard = mount_entry.as_reference_mut()?;
            let ristretto_classloader::FlatReferenceMut::Object(object) = &mut *guard else {
                return Err(InternalError(
                    "fsstatEntry: mount entry is not an object".to_string(),
                ));
            };

            for (name, value) in values {
                object.set_value(name, value)?;
            }
        }

        Ok(Some(Value::Int(0)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (handle, mount_entry, thread);
        // Return -1 to indicate no more entries
        Ok(Some(Value::Int(-1)))
    }
}

#[intrinsic_method("sun/nio/fs/BsdNativeDispatcher.getfsstat()J", Any)]
#[cfg_attr(not(target_os = "macos"), expect(clippy::needless_pass_by_value))]
pub async fn getfsstat<T: Thread + 'static>(
    #[cfg_attr(not(target_os = "macos"), expect(unused_variables))] thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "macos")]
    {
        let result: std::result::Result<Vec<libc::statfs>, i32> = {
            let mut mntbuf: *mut libc::statfs = std::ptr::null_mut();
            #[expect(unsafe_code)]
            // SAFETY: `getmntinfo` populates `mntbuf` with a pointer to a system-managed buffer.
            let count = unsafe { libc::getmntinfo(&raw mut mntbuf, libc::MNT_NOWAIT) };
            if count <= 0 {
                Err(last_errno())
            } else {
                // Copy the entries so we own them (the system buffer may be reused)
                match usize::try_from(count) {
                    Ok(count_usize) => {
                        #[expect(unsafe_code)]
                        // SAFETY: `getmntinfo` succeeded with `count_usize` valid `libc::statfs`
                        // entries at `mntbuf`.
                        let entries =
                            unsafe { std::slice::from_raw_parts(mntbuf, count_usize) }.to_vec();
                        Ok(entries)
                    }
                    Err(_) => Err(last_errno()),
                }
            }
        };
        match result {
            Ok(entries) => {
                let vm = thread.vm()?;
                let handle = bsd_state(&*vm)?.insert(FsstatIterator { entries, index: 0 })?;
                Ok(Some(Value::Long(handle)))
            }
            Err(errno) => Err(throw_unix_exception(&thread, errno).await),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Return 0 as a null handle; fsstat_entry will return -1 immediately
        Ok(Some(Value::Long(0)))
    }
}

#[intrinsic_method("sun/nio/fs/BsdNativeDispatcher.getmntonname0(J)[B", Any)]
pub async fn getmntonname_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let path_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let path = read_native_path(&*vm, path_address)?;

    #[cfg(target_os = "macos")]
    {
        let c_path = to_cstring(&path)?;
        #[expect(unsafe_code)]
        // SAFETY: `libc::statfs` is a plain C struct where an all-zero representation is valid.
        let mut stat_buf: libc::statfs = unsafe { std::mem::zeroed() };
        #[expect(unsafe_code)]
        // SAFETY: `c_path` is a valid NUL-terminated CString and `stat_buf` is a writable `libc::statfs`.
        let result = unsafe { libc::statfs(c_path.as_ptr(), &raw mut stat_buf) };
        if result < 0 {
            return Err(throw_unix_exception(&thread, last_errno()).await);
        }
        #[expect(unsafe_code)]
        // SAFETY: `statfs` succeeded, so `stat_buf.f_mntonname` holds a NUL-terminated C string.
        let mount_name = unsafe {
            std::ffi::CStr::from_ptr(stat_buf.f_mntonname.as_ptr())
                .to_bytes()
                .to_vec()
        };
        let gc = vm.garbage_collector();
        Ok(Some(
            Value::try_new_object_async(gc, Reference::from(mount_name)).await?,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        // Return "/" as default mount point
        let mount_point: Vec<u8> = b"/".to_vec();
        let gc = vm.garbage_collector();
        Ok(Some(
            Value::try_new_object_async(gc, Reference::from(mount_point)).await?,
        ))
    }
}

#[intrinsic_method("sun/nio/fs/BsdNativeDispatcher.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/nio/fs/BsdNativeDispatcher.setattrlist0(JIJJJJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn setattrlist_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let options = parameters.pop_long()?;
    let crtime = parameters.pop_long()?;
    let acctime = parameters.pop_long()?;
    let modtime = parameters.pop_long()?;
    let commonattr = parameters.pop_int()?;
    let path_address = parameters.pop_long()?;

    let vm = thread.vm()?;
    let path = read_native_path(&*vm, path_address)?;

    #[cfg(target_os = "macos")]
    {
        if let Err(errno) =
            set_attrlist_by_path(&path, commonattr, modtime, acctime, crtime, options)
        {
            return Err(throw_unix_exception(&thread, errno).await);
        }
        Ok(None)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (path, commonattr, modtime, acctime, crtime, options);
        Err(InternalError(
            "setattrlist0 is not supported on this platform".to_string(),
        ))
    }
}

/// Build the attribute buffer for setattrlist/fsetattrlist from the timestamp parameters.
/// Each timestamp parameter is nanoseconds since epoch. The commonattr bitmask specifies
/// which attributes to include in the buffer.
#[cfg(target_os = "macos")]
fn build_attrlist_buf(
    commonattr: i32,
    modtime: i64,
    acctime: i64,
    crtime: i64,
    _options: i64,
) -> (AttrList, Vec<libc::timespec>) {
    #[expect(clippy::cast_sign_loss)]
    let mask = commonattr as u32;
    let attrlist = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: mask,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };

    // Attributes must be written to the buffer in the order defined by the bitmask
    // (lowest bit first): CRTIME (0x200) < MODTIME (0x400) < ACCTIME (0x1000)
    let mut buf = Vec::new();
    let nanos_to_timespec = |nanos: i64| libc::timespec {
        tv_sec: nanos / 1_000_000_000,
        tv_nsec: nanos % 1_000_000_000,
    };

    if mask & ATTR_CMN_CRTIME != 0 {
        buf.push(nanos_to_timespec(crtime));
    }
    if mask & ATTR_CMN_MODTIME != 0 {
        buf.push(nanos_to_timespec(modtime));
    }
    if mask & ATTR_CMN_ACCTIME != 0 {
        buf.push(nanos_to_timespec(acctime));
    }

    (attrlist, buf)
}

#[cfg(target_os = "macos")]
fn set_attrlist_by_path(
    path: &[u8],
    commonattr: i32,
    modtime: i64,
    acctime: i64,
    crtime: i64,
    options: i64,
) -> std::result::Result<(), i32> {
    let c_path = CString::new(path).map_err(|_| 22)?; // EINVAL
    let (mut attr, mut buf) = build_attrlist_buf(commonattr, modtime, acctime, crtime, options);

    if buf.is_empty() {
        return Ok(());
    }

    let buf_size = buf.len() * size_of::<libc::timespec>();
    #[expect(unsafe_code)]
    // SAFETY: `c_path` is a valid CString, `attr` is a valid `AttrList`, and `buf` has `buf_size`
    // initialized bytes.
    let result = unsafe {
        setattrlist(
            c_path.as_ptr(),
            std::ptr::from_mut(&mut attr).cast::<libc::c_void>(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf_size,
            options.cast_unsigned(),
        )
    };
    if result < 0 {
        return Err(last_errno());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn set_attrlist_by_fd(
    fd: i32,
    commonattr: i32,
    modtime: i64,
    acctime: i64,
    crtime: i64,
    options: i64,
) -> std::result::Result<(), i32> {
    let (mut attr, mut buf) = build_attrlist_buf(commonattr, modtime, acctime, crtime, options);

    if buf.is_empty() {
        return Ok(());
    }

    let buf_size = buf.len() * size_of::<libc::timespec>();
    #[expect(unsafe_code)]
    // SAFETY: `attr` is a valid `AttrList`, `buf` has `buf_size` initialized bytes, and an invalid
    // `fd` fails with errno.
    let result = unsafe {
        fsetattrlist(
            fd,
            std::ptr::from_mut(&mut attr).cast::<libc::c_void>(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf_size,
            options.cast_unsigned(),
        )
    };
    if result < 0 {
        return Err(last_errno());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a null-terminated C string into native memory and return its address.
    fn write_cstring_to_native<V: VM>(vm: &V, s: &str) -> i64 {
        let mut bytes = s.as_bytes().to_vec();
        bytes.push(0);
        let addr = vm
            .native_memory()
            .allocate(bytes.len())
            .expect("native memory allocation");
        vm.native_memory().write_bytes(addr, &bytes);
        addr
    }

    #[tokio::test]
    async fn test_clonefile_0_empty_path() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let empty_path = write_cstring_to_native(&*vm, "");
        let mut params = Parameters::default();
        params.push_long(empty_path); // src address
        params.push_long(empty_path); // dst address
        params.push_int(0); // flags
        let result = clonefile_0(thread, params).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    async fn test_clonefile_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = clonefile_0(thread, Parameters::default()).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }

    #[tokio::test]
    #[cfg(target_family = "unix")]
    async fn test_clonefile_0_nonexistent_path() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let src_addr = write_cstring_to_native(&*vm, "/nonexistent_clonefile_src");
        let dst_addr = write_cstring_to_native(&*vm, "/nonexistent_clonefile_dst");
        let mut params = Parameters::default();
        params.push_long(src_addr);
        params.push_long(dst_addr);
        params.push_int(0);
        let result = clonefile_0(thread, params).await;
        assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
    }

    #[tokio::test]
    async fn test_endfsstat_null_handle() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push_long(0); // null handle
        let result = endfsstat(thread, params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_endfsstat_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = endfsstat(thread, Parameters::default());
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }

    #[tokio::test]
    async fn test_fsetattrlist_0_empty_attrs() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push_int(0); // fd
        params.push_int(0); // commonattr = 0 (no attrs to set)
        params.push_long(0); // modtime
        params.push_long(0); // acctime
        params.push_long(0); // crtime
        params.push_long(0); // btime
        let result = fsetattrlist_0(thread, params).await;
        #[cfg(target_os = "macos")]
        assert!(result.is_ok());
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(
            result,
            Err(ristretto_types::Error::InternalError(_))
        ));
    }

    #[tokio::test]
    async fn test_fsetattrlist_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fsetattrlist_0(thread, Parameters::default()).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }

    #[tokio::test]
    async fn test_fsstat_entry_null_handle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let mut params = Parameters::default();
        params.push_long(0); // null handle
        params.push(Value::Object(None)); // null mount entry
        let result = fsstat_entry(thread, params).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some(Value::Int(-1)));
    }

    #[tokio::test]
    async fn test_fsstat_entry_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fsstat_entry(thread, Parameters::default()).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }

    #[tokio::test]
    #[cfg(target_os = "macos")]
    async fn test_getfsstat_and_endfsstat() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = getfsstat(thread.clone(), Parameters::default()).await;
        assert!(result.is_ok());
        let value = result.unwrap().expect("should return a value");
        match value {
            Value::Long(handle) => {
                assert_ne!(handle, 0, "should return a valid handle");
                // Clean up
                let mut params = Parameters::default();
                params.push_long(handle);
                let result = endfsstat(thread, params);
                assert!(result.is_ok());
            }
            _ => panic!("Expected Long value"),
        }
    }

    #[tokio::test]
    #[cfg(not(target_os = "macos"))]
    async fn test_getfsstat_non_macos() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = getfsstat(thread, Parameters::default()).await;
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Some(Value::Long(0)));
    }

    #[tokio::test]
    async fn test_getmntonname_0_empty_path() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let empty_path = write_cstring_to_native(&*vm, "");
        let mut params = Parameters::default();
        params.push_long(empty_path);
        let result = getmntonname_0(thread, params).await;
        #[cfg(not(target_os = "macos"))]
        {
            // Non-macOS returns "/" as default mount point
            assert!(result.is_ok());
        }
        #[cfg(target_os = "macos")]
        {
            // Empty path causes statfs to fail with UnixException
            assert!(matches!(result, Err(ristretto_types::Error::Throwable(_))));
        }
    }

    #[tokio::test]
    async fn test_getmntonname_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = getmntonname_0(thread, Parameters::default()).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }

    #[tokio::test]
    async fn test_getmntonname_0_success() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let path_addr = write_cstring_to_native(&*vm, "/");
        let mut params = Parameters::default();
        params.push_long(path_addr);
        let result = getmntonname_0(thread, params).await;
        assert!(result.is_ok());
        let value = result.unwrap();
        assert!(value.is_some());
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_setattrlist_0_empty_attrs() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let empty_path = write_cstring_to_native(&*vm, "");
        let mut params = Parameters::default();
        params.push_long(empty_path);
        params.push_int(0); // commonattr = 0 (no attrs to set)
        params.push_long(0); // modtime
        params.push_long(0); // acctime
        params.push_long(0); // crtime
        params.push_long(0); // btime
        let result = setattrlist_0(thread, params).await;
        #[cfg(target_os = "macos")]
        assert!(result.is_ok());
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(
            result,
            Err(ristretto_types::Error::InternalError(_))
        ));
    }

    #[tokio::test]
    async fn test_setattrlist_0_default_params() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = setattrlist_0(thread, Parameters::default()).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::ParametersUnderflow)
        ));
    }
}
