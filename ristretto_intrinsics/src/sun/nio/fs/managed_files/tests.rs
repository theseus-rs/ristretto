use super::*;
use ristretto_types::VM;

async fn test_vm() -> (impl VM, impl std::ops::Deref) {
    let (vm, _thread) = crate::test::thread().await.expect("thread");
    let vm_ref = vm;
    (vm_ref.clone(), vm_ref)
}

fn temp_path(name: &str) -> std::path::PathBuf {
    std::env::current_dir().expect("current dir").join(name)
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_windows_range_locks() {
    let (vm, _hold) = test_vm().await;
    let temp_file = tempfile::NamedTempFile::new().expect("temp file");
    let first = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp_file.path())
        .await
        .expect("first file");
    let second = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp_file.path())
        .await
        .expect("second file");
    let first_fd = 9_901;
    let second_fd = 9_902;
    vm.file_handles()
        .insert(first_fd, FileHandle::from((first, false)))
        .await
        .expect("first handle");
    vm.file_handles()
        .insert(second_fd, FileHandle::from((second, false)))
        .await
        .expect("second handle");

    assert_eq!(
        0,
        lock_range(&vm, first_fd, 0, 1, false, false)
            .await
            .expect("first lock")
    );
    assert_eq!(
        -1,
        lock_range(&vm, second_fd, 0, 1, false, false)
            .await
            .expect("conflicting lock")
    );
    assert_eq!(
        0,
        lock_range(&vm, second_fd, 1, 1, false, false)
            .await
            .expect("disjoint lock")
    );
    unlock_range(&vm, first_fd, 0, 1)
        .await
        .expect("first unlock");
    unlock_range(&vm, second_fd, 1, 1)
        .await
        .expect("second unlock");
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_open_read_write_close() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_open_rw.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
        0o644,
    )
    .await
    .expect("open");

    let data = b"managed_files test";
    let written = write(&vm, fd, data).await.expect("write");
    assert_eq!(written, data.len());

    seek(&vm, fd, std::io::SeekFrom::Start(0))
        .await
        .expect("seek");

    let mut buf = vec![0u8; data.len()];
    let n = read(&vm, fd, &mut buf).await.expect("read");
    assert_eq!(n, data.len());
    assert_eq!(&buf, data);

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_write_all() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_write_all.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
        0o644,
    )
    .await
    .expect("open");

    let data = b"write_all test data";
    write_all(&vm, fd, data).await.expect("write_all");

    seek(&vm, fd, std::io::SeekFrom::Start(0))
        .await
        .expect("seek");
    let mut buf = vec![0u8; data.len()];
    let n = read(&vm, fd, &mut buf).await.expect("read");
    assert_eq!(n, data.len());
    assert_eq!(&buf, data);

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn test_write_all_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = write_all(&vm, 999_999, b"data").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn test_read_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let mut buf = [0u8; 16];
    let result = read(&vm, 999_999, &mut buf).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn test_write_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = write(&vm, 999_999, b"data").await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn test_close_nonexistent_fd() {
    let (vm, _hold) = test_vm().await;
    let fh = vm.file_handles();
    // Closing a non-existent fd should not panic
    close(fh, 999_999).await;
}

#[tokio::test]
async fn test_metadata_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = metadata(&vm, 999_999).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_metadata_success() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_metadata.tmp");
    std::fs::write(&path, b"metadata test").unwrap();

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(fh, rm, path.to_str().unwrap(), 0, 0)
        .await
        .expect("open");

    let meta = metadata(&vm, fd).await.expect("metadata");
    assert!(meta.len() > 0);

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn test_seek_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = seek(&vm, 999_999, std::io::SeekFrom::Start(0)).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn test_sync_all_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = sync_all(&vm, 999_999).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn test_sync_data_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = sync_data(&vm, 999_999).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
async fn test_set_len_bad_fd() {
    let (vm, _hold) = test_vm().await;
    let result = set_len(&vm, 999_999, 100).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_set_len_success() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_set_len.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
        0o644,
    )
    .await
    .expect("open");

    set_len(&vm, fd, 42).await.expect("set_len");
    let meta = metadata(&vm, fd).await.expect("metadata");
    assert_eq!(meta.len(), 42);

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_sync_all_success() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_sync_all.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
        0o644,
    )
    .await
    .expect("open");

    write_all(&vm, fd, b"sync test").await.expect("write_all");
    sync_all(&vm, fd).await.expect("sync_all");

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_sync_data_success() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_sync_data.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
        0o644,
    )
    .await
    .expect("open");

    write_all(&vm, fd, b"sync data test")
        .await
        .expect("write_all");
    sync_data(&vm, fd).await.expect("sync_data");

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_try_clone() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_try_clone.tmp");
    std::fs::write(&path, b"clone test data").unwrap();

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(fh, rm, path.to_str().unwrap(), 0, 0)
        .await
        .expect("open");

    let cloned_fd = try_clone(&vm, fd).await.expect("try_clone");
    assert_ne!(fd, cloned_fd);

    let mut buf = vec![0u8; 15];
    let n = read(&vm, cloned_fd, &mut buf).await.expect("read cloned");
    assert_eq!(n, 15);
    assert_eq!(&buf, b"clone test data");

    close(fh, fd).await;
    close(fh, cloned_fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_read_at_write_at() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_read_write_at.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
        0o644,
    )
    .await
    .expect("open");

    // Write at offset 5
    let data = b"hello";
    let n = write_at(&vm, fd, data, 5).await.expect("write_at");
    assert_eq!(n, data.len());

    // Read at offset 5
    let mut buf = vec![0u8; 5];
    let n = read_at(&vm, fd, &mut buf, 5).await.expect("read_at");
    assert_eq!(n, 5);
    assert_eq!(&buf, b"hello");

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(any(target_family = "unix", target_os = "windows"))]
async fn test_readv_writev() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_readv_writev.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    #[cfg(target_family = "unix")]
    let flags = libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC;
    #[cfg(target_os = "windows")]
    let flags = 0x40 | 0x2 | 0x200;
    let fd = open(fh, rm, path.to_str().unwrap(), flags, 0o644)
        .await
        .expect("open");

    let chunks = vec![b"hello ".to_vec(), b"world".to_vec()];
    let n = writev(&vm, fd, chunks).await.expect("writev");
    assert_eq!(n, 11);

    seek(&vm, fd, std::io::SeekFrom::Start(0))
        .await
        .expect("seek");

    let bufs = vec![vec![0u8; 6], vec![0u8; 5]];
    let (n, filled) = readv(&vm, fd, bufs).await.expect("readv");
    assert_eq!(n, 11);
    assert_eq!(
        filled.first().map(Vec::as_slice),
        Some(b"hello ".as_slice())
    );
    assert_eq!(filled.get(1).map(Vec::as_slice), Some(b"world".as_slice()));

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_readv_returns_after_one_partial_socket_read() {
    use std::io::Write;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let (reader, mut writer) = UnixStream::pair().expect("socket pair");
    writer.write_all(b"abc").expect("write available bytes");

    let owned: OwnedFd = reader.into();
    let std_file: std::fs::File = owned.into();
    let fd = i64::from(std_file.as_raw_fd());
    let file = tokio::fs::File::from_std(std_file);
    let (vm, _hold) = test_vm().await;
    let file_handles = vm.file_handles();
    file_handles
        .insert(
            fd,
            FileHandle {
                file,
                append: false,
                mode: FileModeFlags::READ_ONLY,
            },
        )
        .await
        .expect("insert socket handle");

    let (read, chunks) = tokio::time::timeout(
        Duration::from_secs(1),
        readv(&vm, fd, vec![vec![0; 2], vec![0; 3]]),
    )
    .await
    .expect("readv must not wait for the remaining bytes")
    .expect("readv");
    assert_eq!(3, read);
    assert_eq!(Some(b"ab".as_slice()), chunks.first().map(Vec::as_slice));
    assert_eq!(Some(&b'c'), chunks.get(1).and_then(|chunk| chunk.first()));

    close(file_handles, fd).await;
}

#[tokio::test]
#[cfg(target_os = "windows")]
async fn test_open_forwards_windows_share_mode() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_windows_sharing.tmp");
    std::fs::write(&path, b"sharing").expect("create shared file");

    let file_handles = vm.file_handles();
    let resource_manager = vm.resource_manager();
    let first = open_with_windows_options(
        file_handles,
        resource_manager,
        path.to_str().expect("utf-8 path"),
        2,
        0,
        0x7,
        0,
    )
    .await
    .expect("first open");
    let second = open_with_windows_options(
        file_handles,
        resource_manager,
        path.to_str().expect("utf-8 path"),
        2,
        0,
        0x7,
        0,
    )
    .await
    .expect("second writable open");

    std::fs::remove_file(&path).expect("share-delete open");
    close(file_handles, first).await;
    close(file_handles, second).await;
}

#[tokio::test]
#[cfg(target_os = "windows")]
async fn test_open_forwards_open_reparse_point_flag() {
    use std::os::windows::fs::{MetadataExt, symlink_file};

    let (vm, _hold) = test_vm().await;
    let directory = tempfile::tempdir().expect("temp directory");
    let target = directory.path().join("target");
    let link = directory.path().join("link");
    std::fs::write(&target, b"target").expect("create target");
    if let Err(error) = symlink_file(&target, &link) {
        // Local Windows accounts may lack SeCreateSymbolicLinkPrivilege. GitHub-hosted
        // runners with Developer Mode exercise the full assertion below.
        assert_eq!(Some(1314), error.raw_os_error());
        return;
    }

    let file_handles = vm.file_handles();
    let fd = open_with_windows_options(
        file_handles,
        vm.resource_manager(),
        link.to_str().expect("utf-8 path"),
        0,
        0,
        0x7,
        0x0020_0000, // FILE_FLAG_OPEN_REPARSE_POINT
    )
    .await
    .expect("open reparse point");
    let metadata = metadata(&vm, fd).await.expect("link metadata");
    assert_ne!(0, metadata.file_attributes() & 0x0000_0400);
    close(file_handles, fd).await;
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_lock_unlock() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_lock.tmp");
    std::fs::write(&path, b"lock test").unwrap();

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(fh, rm, path.to_str().unwrap(), libc::O_RDWR, 0)
        .await
        .expect("open");

    let result = lock(&vm, fd, false, true).await.expect("lock");
    assert_eq!(result, 0);

    unlock(&vm, fd).await.expect("unlock");

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_lock_shared() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_lock_shared.tmp");
    std::fs::write(&path, b"shared lock test").unwrap();

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(fh, rm, path.to_str().unwrap(), 0, 0)
        .await
        .expect("open");

    let result = lock(&vm, fd, true, true).await.expect("lock shared");
    assert_eq!(result, 0);

    unlock(&vm, fd).await.expect("unlock");

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_open_exclusive() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_open_excl.tmp");
    let _ = std::fs::remove_file(&path);

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
        0o644,
    )
    .await
    .expect("open exclusive");

    // Opening again with O_EXCL should fail
    let result = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
        0o644,
    )
    .await;
    assert!(result.is_err());

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn test_open_nonexistent() {
    let (vm, _hold) = test_vm().await;
    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let result = open(fh, rm, "/nonexistent_path_xyz123/file.tmp", 0, 0).await;
    assert!(result.is_err());
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_open_append() {
    let (vm, _hold) = test_vm().await;
    let path = temp_path("_test_mf_append.tmp");
    std::fs::write(&path, b"initial").unwrap();

    let fh = vm.file_handles();
    let rm = vm.resource_manager();
    let fd = open(
        fh,
        rm,
        path.to_str().unwrap(),
        libc::O_WRONLY | libc::O_APPEND,
        0,
    )
    .await
    .expect("open append");

    write_all(&vm, fd, b" appended").await.expect("write");
    close(fh, fd).await;

    let content = std::fs::read(&path).unwrap();
    assert_eq!(content, b"initial appended");

    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
#[cfg(target_family = "unix")]
async fn test_locking_nonblocking_and_error_paths() {
    let (vm, _hold) = test_vm().await;
    let fh = vm.file_handles();
    let rm = vm.resource_manager();

    // Bad fd errors across lock, unlock, lock_range, unlock_range.
    assert!(lock(&vm, 999_999, false, false).await.is_err());
    assert!(unlock(&vm, 999_999).await.is_err());
    assert!(lock_range(&vm, 999_999, 0, 10, false, false).await.is_err());
    assert!(unlock_range(&vm, 999_999, 0, 10).await.is_err());

    let path = temp_path("_test_mf_lock_edges.tmp");
    std::fs::write(&path, b"lock edge test data").unwrap();
    let fd = open(fh, rm, path.to_str().unwrap(), libc::O_RDWR, 0)
        .await
        .expect("open");

    // Non-blocking shared and exclusive locks + unlock.
    assert_eq!(
        lock(&vm, fd, true, false).await.expect("try_lock_shared"),
        0
    );
    unlock(&vm, fd).await.expect("unlock shared");
    assert_eq!(lock(&vm, fd, false, false).await.expect("try_lock"), 0);
    unlock(&vm, fd).await.expect("unlock exclusive");

    // Range lock/unlock with i64::MAX (EOF) and overflow errors on position/size.
    assert!(
        lock_range(&vm, fd, u64::MAX, 10, false, false)
            .await
            .is_err()
    );
    assert!(
        lock_range(&vm, fd, 0, u64::MAX, false, false)
            .await
            .is_err()
    );
    assert!(unlock_range(&vm, fd, u64::MAX, 10).await.is_err());
    assert!(unlock_range(&vm, fd, 0, u64::MAX).await.is_err());
    assert_eq!(
        lock_range(&vm, fd, 0, i64::MAX.cast_unsigned(), false, false)
            .await
            .expect("lock to eof"),
        0
    );
    unlock_range(&vm, fd, 0, i64::MAX.cast_unsigned())
        .await
        .expect("unlock to eof");

    close(fh, fd).await;
    let _ = std::fs::remove_file(&path);
}

#[cfg(unix)]
#[tokio::test]
async fn test_stdio_read_while_another_file_is_blocked() -> ristretto_types::Result<()> {
    use std::os::fd::OwnedFd;
    use std::time::Duration;

    let (vm, _thread, _) = crate::test::version_thread_with_stdio(
        ristretto_classloader::JAVA_25_VERSION,
        b"x".to_vec(),
    )
    .await?;
    let (reader, writer) = std::io::pipe()?;
    let file = tokio::fs::File::from_std(OwnedFd::from(reader).into());
    vm.file_handles()
        .insert(42, FileHandle::from((file, false)))
        .await?;

    // Poll the pipe first so that its read is already pending when stdin runs.
    let mut byte = [0];
    let mut blocked = std::pin::pin!(read(&*vm, 42, &mut byte));
    tokio::select! {
        biased;
        result = &mut blocked => panic!("pipe returned early: {result:?}"),
        () = tokio::task::yield_now() => {}
    }
    let mut input = [0];
    let result = tokio::time::timeout(Duration::from_secs(2), read(&*vm, 0, &mut input)).await;
    drop(writer);
    assert_eq!(blocked.await?, 0);
    assert_eq!(
        result.expect("stdin waited for an unrelated descriptor")?,
        1
    );
    assert_eq!(input, *b"x");
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn test_stdio_write_and_flush_use_blocking_workers() -> ristretto_types::Result<()> {
    use std::io::Write;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct ShortWriter {
        worker: std::thread::ThreadId,
        data: Vec<u8>,
        flushes: usize,
    }

    impl Write for ShortWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            assert_ne!(self.worker, std::thread::current().id());
            self.data.extend(buf.iter().take(2));
            Ok(buf.len().min(2))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            assert_ne!(self.worker, std::thread::current().id());
            self.flushes += 1;
            Ok(())
        }
    }

    let output = Arc::new(Mutex::new(ShortWriter {
        worker: std::thread::current().id(),
        data: Vec::new(),
        flushes: 0,
    }));
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdout(output.clone())
        .stderr(output.clone())
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    assert_eq!(write(&*vm, 1, b"abc").await?, 2);
    assert_eq!(writev(&*vm, 2, vec![vec![b'c'], b"de".to_vec()]).await?, 2);
    write_all(&*vm, 1, b"efgh").await?;
    sync_all(&*vm, 2).await?;
    let writer = output.lock().await;
    assert_eq!(writer.data, b"abcdefgh");
    assert_eq!(writer.flushes, 4);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn test_stdio_channel_flush_error_preserves_progress() -> ristretto_types::Result<()> {
    use std::io::{ErrorKind, Write};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    #[derive(Default)]
    struct BufferedOutput {
        bytes: Vec<u8>,
        blocked: bool,
    }
    impl Write for BufferedOutput {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.bytes.extend(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if self.blocked {
                Err(ErrorKind::WouldBlock.into())
            } else {
                Ok(())
            }
        }
    }

    let writer = Arc::new(Mutex::new(BufferedOutput::default()));
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdout(writer.clone())
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    writer.lock().await.blocked = true;
    assert_eq!(write(&*vm, 1, b"X").await?, 1);
    assert_eq!(
        writev(&*vm, 1, vec![vec![b'Y']])
            .await
            .expect_err("pending flush")
            .kind(),
        ErrorKind::WouldBlock
    );
    writer.lock().await.blocked = false;
    assert_eq!(write(&*vm, 1, b"Y").await?, 1);
    assert_eq!(writer.lock().await.bytes, b"XY");
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn test_managed_files_stdio_and_bad_fd_queries() -> ristretto_types::Result<()> {
    use std::io::ErrorKind;

    let (vm, _thread, _) = crate::test::version_thread_with_stdio(
        ristretto_classloader::JAVA_25_VERSION,
        b"x".to_vec(),
    )
    .await?;

    assert_eq!(
        size(&*vm, 99_999).await.expect_err("bad fd").kind(),
        ErrorKind::NotFound
    );
    assert!(!is_regular_file(&*vm, 99_999).await);
    assert_eq!(
        is_other(&*vm, 99_999).await.expect_err("bad fd").kind(),
        ErrorKind::NotFound
    );
    assert!(is_other(&*vm, 0).await?);
    assert_eq!(
        available(&*vm, 99_999).await.expect_err("bad fd").kind(),
        ErrorKind::NotFound
    );
    assert_eq!(available(&*vm, 0).await?, 0);
    let mut buf = [0u8; 4];
    assert_eq!(
        read_at(&*vm, 99_999, &mut buf, 0)
            .await
            .expect_err("bad fd")
            .kind(),
        ErrorKind::NotFound
    );
    assert!(readv(&*vm, 1, vec![vec![0; 4]]).await.is_err());
    assert_eq!(readv(&*vm, 0, vec![]).await?.0, 0);
    let (read_count, chunks) = readv(&*vm, 0, vec![vec![0; 1], vec![0; 4]]).await?;
    assert_eq!(read_count, 1);
    assert_eq!(chunks.first().map(Vec::as_slice), Some(&b"x"[..]));
    assert_eq!(write(&*vm, 1, b"").await?, 0);
    write_all(&*vm, 1, b"").await?;
    assert!(write_at(&*vm, 0, b"a", 0).await.is_err());
    #[cfg(target_family = "unix")]
    {
        assert!(lock(&*vm, 0, true, false).await.is_err());
        assert!(unlock(&*vm, 0).await.is_err());
    }
    assert_eq!(
        try_clone(&*vm, 0)
            .await
            .expect_err("redirected clone")
            .kind(),
        ErrorKind::Unsupported
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test]
async fn test_managed_files_transfer_and_stderr_close() -> ristretto_types::Result<()> {
    use std::io::{ErrorKind, Write};
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct BrokenStderrFlush;
    impl Write for BrokenStderrFlush {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::new(ErrorKind::BrokenPipe, "flush failed"))
        }
    }

    let (vm, _thread, _) =
        crate::test::version_thread_with_stdio(ristretto_classloader::JAVA_25_VERSION, Vec::new())
            .await?;

    let temp = tempfile::NamedTempFile::new()?;
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp.path())
        .await?;
    let fd = 9_950;
    vm.file_handles()
        .insert(fd, FileHandle::from((file, false)))
        .await?;
    write_all(&*vm, fd, b"abcd").await?;
    assert_eq!(size(&*vm, fd).await?, 4);
    assert!(!is_other(&*vm, fd).await?);

    #[cfg(unix)]
    {
        assert!(
            transfer_regular(&*vm, 1, fd, vec![0; 4], Some(0))
                .await
                .is_err()
        );
        assert!(
            transfer_regular(&*vm, fd, 0, vec![0; 4], Some(0))
                .await
                .is_err()
        );
        assert!(
            transfer_regular(&*vm, 0, fd, vec![0; 4], Some(0))
                .await
                .is_err()
        );
        seek(&*vm, fd, std::io::SeekFrom::Start(0)).await?;
        assert_eq!(
            transfer_regular(&*vm, fd, fd, vec![0; 4], Some(4)).await?,
            4
        );
        assert_eq!(size(&*vm, fd).await?, 8);
        seek(&*vm, fd, std::io::SeekFrom::End(0)).await?;
        assert_eq!(
            transfer_regular(&*vm, fd, fd, vec![0; 4], Some(8)).await?,
            0
        );
    }
    close(vm.file_handles(), fd).await;

    let broken_config = ristretto_vm::ConfigurationBuilder::new()
        .stderr(Arc::new(Mutex::new(BrokenStderrFlush)))
        .batch_compilation(false)
        .build()?;
    let broken_vm = ristretto_vm::VM::new(broken_config).await?;
    assert_eq!(
        sync_all(&*broken_vm, 2)
            .await
            .expect_err("sync flush failure")
            .kind(),
        ErrorKind::BrokenPipe
    );
    assert_eq!(write(&*broken_vm, 2, b"e").await?, 1);
    assert!(stdio::check_close(&*broken_vm, 2).is_err());
    assert!(stdio::check_close(&*broken_vm, 99_999).is_ok());
    Ok(())
}

#[cfg(target_family = "unix")]
#[tokio::test]
async fn test_lock_nonblocking_conflict_returns_minus_one() -> ristretto_types::Result<()> {
    let (vm, _hold) = test_vm().await;
    let temp = tempfile::NamedTempFile::new()?;
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp.path())?;
    holder.lock()?;
    let target = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(temp.path())
        .await?;
    let fd = 9_951;
    vm.file_handles()
        .insert(fd, FileHandle::from((target, false)))
        .await?;
    assert_eq!(lock(&vm, fd, true, false).await?, -1);
    assert_eq!(lock(&vm, fd, false, false).await?, -1);
    close(vm.file_handles(), fd).await;
    holder.unlock()?;
    Ok(())
}
