//! Per-VM ownership for libc resources represented as opaque Java `long` values.

use portable_atomic::AtomicI64;
use ristretto_types::{Result, VM};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const FIRST_HANDLE: i64 = 0x6000_0000_0000_0000;

#[derive(Debug)]
struct NativeResources {
    next_handle: AtomicI64,
    files: Mutex<HashMap<i64, usize>>,
    directories: Mutex<HashMap<i64, usize>>,
}

impl NativeResources {
    fn new() -> Self {
        Self {
            next_handle: AtomicI64::new(FIRST_HANDLE),
            files: Mutex::new(HashMap::new()),
            directories: Mutex::new(HashMap::new()),
        }
    }

    fn next_handle(&self) -> i64 {
        self.next_handle.fetch_add(1, Ordering::Relaxed)
    }
}

impl Drop for NativeResources {
    #[expect(unsafe_code)]
    fn drop(&mut self) {
        if let Ok(files) = self.files.get_mut() {
            for pointer in files.drain().map(|(_, pointer)| pointer) {
                // SAFETY: Every pointer in `self.files` is an owned `FILE*` drained once on drop.
                unsafe {
                    libc::fclose(pointer as *mut libc::FILE);
                }
            }
        }
        if let Ok(directories) = self.directories.get_mut() {
            for pointer in directories.drain().map(|(_, pointer)| pointer) {
                // SAFETY: Every pointer in `self.directories` is an owned `DIR*` drained once on drop.
                unsafe {
                    libc::closedir(pointer as *mut libc::DIR);
                }
            }
        }
    }
}

fn resources<V: VM + ?Sized>(vm: &V) -> Result<Arc<NativeResources>> {
    vm.resource_manager().get_or_init(NativeResources::new)
}

pub(crate) fn insert_file<V: VM + ?Sized>(vm: &V, pointer: *mut libc::FILE) -> Result<i64> {
    let resources = match resources(vm) {
        Ok(resources) => resources,
        Err(error) => {
            #[expect(unsafe_code)]
            // SAFETY: Ownership of `pointer` was transferred to `insert_file`; close on error.
            unsafe {
                libc::fclose(pointer);
            }
            return Err(error);
        }
    };
    let handle = resources.next_handle();
    let Ok(mut files) = resources.files.lock() else {
        #[expect(unsafe_code)]
        // SAFETY: Ownership of `pointer` was transferred to `insert_file`; close on poisoned lock.
        unsafe {
            libc::fclose(pointer);
        }
        return Err(ristretto_types::Error::InternalError(
            "native file lock poisoned".into(),
        ));
    };
    files.insert(handle, pointer as usize);
    Ok(handle)
}

pub(crate) fn with_file<V, F, R>(vm: &V, handle: i64, operation: F) -> Result<Option<R>>
where
    V: VM + ?Sized,
    F: FnOnce(*mut libc::FILE) -> R,
{
    let resources = resources(vm)?;
    let files = resources
        .files
        .lock()
        .map_err(|_| ristretto_types::Error::InternalError("native file lock poisoned".into()))?;
    Ok(files
        .get(&handle)
        .map(|pointer| operation(*pointer as *mut libc::FILE)))
}

pub(crate) fn take_file<V: VM + ?Sized>(vm: &V, handle: i64) -> Result<Option<usize>> {
    let resources = resources(vm)?;
    Ok(resources
        .files
        .lock()
        .map_err(|_| ristretto_types::Error::InternalError("native file lock poisoned".into()))?
        .remove(&handle))
}

pub(crate) fn insert_directory<V: VM + ?Sized>(vm: &V, pointer: *mut libc::DIR) -> Result<i64> {
    let resources = match resources(vm) {
        Ok(resources) => resources,
        Err(error) => {
            #[expect(unsafe_code)]
            // SAFETY: Ownership of `pointer` was transferred to `insert_directory`; close on error.
            unsafe {
                libc::closedir(pointer);
            }
            return Err(error);
        }
    };
    let handle = resources.next_handle();
    let Ok(mut directories) = resources.directories.lock() else {
        #[expect(unsafe_code)]
        // SAFETY: Ownership of `pointer` was transferred to `insert_directory`; close on poisoned lock.
        unsafe {
            libc::closedir(pointer);
        }
        return Err(ristretto_types::Error::InternalError(
            "native directory lock poisoned".into(),
        ));
    };
    directories.insert(handle, pointer as usize);
    Ok(handle)
}

pub(crate) fn with_directory<V, F, R>(vm: &V, handle: i64, operation: F) -> Result<Option<R>>
where
    V: VM + ?Sized,
    F: FnOnce(*mut libc::DIR) -> R,
{
    let resources = resources(vm)?;
    let directories = resources.directories.lock().map_err(|_| {
        ristretto_types::Error::InternalError("native directory lock poisoned".into())
    })?;
    Ok(directories
        .get(&handle)
        .map(|pointer| operation(*pointer as *mut libc::DIR)))
}

pub(crate) fn take_directory<V: VM + ?Sized>(vm: &V, handle: i64) -> Result<Option<usize>> {
    let resources = resources(vm)?;
    Ok(resources
        .directories
        .lock()
        .map_err(|_| {
            ristretto_types::Error::InternalError("native directory lock poisoned".into())
        })?
        .remove(&handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[expect(
        unsafe_code,
        reason = "open libc FILE* and DIR* handles for native_resources tests"
    )]
    #[tokio::test]
    async fn test_native_resources_file_directory_and_drop() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let dir = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let file_path = dir.path().join("res.txt");
        std::fs::write(&file_path, b"hello")?;
        let c_file = std::ffi::CString::new(file_path.to_str().expect("path")).expect("cstr");
        let c_dir = std::ffi::CString::new(dir.path().to_str().expect("dir")).expect("cstr");

        // File insert / with / take
        // SAFETY: valid C strings for fopen.
        let fp1 = unsafe { libc::fopen(c_file.as_ptr(), c"r".as_ptr()) };
        assert!(!fp1.is_null());
        let h1 = insert_file(&*vm, fp1)?;
        assert_eq!(with_file(&*vm, h1, |p| !p.is_null())?, Some(true));
        assert_eq!(with_file(&*vm, h1 + 999, |_| true)?, None);
        let taken = take_file(&*vm, h1)?.expect("taken file");
        // SAFETY: ownership transferred back from `take_file`.
        unsafe {
            libc::fclose(taken as *mut libc::FILE);
        }
        assert_eq!(take_file(&*vm, h1)?, None);

        // Directory insert / with / take
        // SAFETY: valid C string for opendir.
        let dp1 = unsafe { libc::opendir(c_dir.as_ptr()) };
        assert!(!dp1.is_null());
        let dh1 = insert_directory(&*vm, dp1)?;
        assert_eq!(with_directory(&*vm, dh1, |p| !p.is_null())?, Some(true));
        assert_eq!(with_directory(&*vm, dh1 + 999, |_| true)?, None);
        let taken_dir = take_directory(&*vm, dh1)?.expect("taken dir");
        // SAFETY: ownership transferred back from `take_directory`.
        unsafe {
            libc::closedir(taken_dir as *mut libc::DIR);
        }
        assert_eq!(take_directory(&*vm, dh1)?, None);

        // Direct Drop cleanup of unclosed FILE* and DIR*
        // SAFETY: valid C strings for fopen/opendir.
        let fp2 = unsafe { libc::fopen(c_file.as_ptr(), c"r".as_ptr()) };
        // SAFETY: valid C string for opendir.
        let dp2 = unsafe { libc::opendir(c_dir.as_ptr()) };
        assert!(!fp2.is_null() && !dp2.is_null());
        {
            let nr = NativeResources::new();
            assert!(format!("{nr:?}").contains("NativeResources"));
            nr.files.lock().expect("lock").insert(1, fp2 as usize);
            nr.directories.lock().expect("lock").insert(2, dp2 as usize);
        }
        Ok(())
    }
}
