//! Use a child for inherited descriptors so other tests never see the substitutions.
use super::*;
use std::io::{Seek, Write};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const CHILD: &str = "RISTRETTO_STDIO_CHILD";

async fn run_child(input: impl Into<Stdio>, output: impl Into<Stdio>, mode: &str) -> Result<()> {
    let name = std::thread::current()
        .name()
        .expect("libtest thread name")
        .to_owned();
    let status = timeout(
        Duration::from_secs(20),
        Command::new(std::env::current_exe()?)
            .args(["--nocapture", "--exact", &name])
            .env(CHILD, mode)
            .stdin(input)
            .stdout(output)
            .kill_on_drop(true)
            .status(),
    )
    .await
    .expect("stdio operation hung")?;
    assert!(status.success(), "{name} failed in subprocess: {status}");
    Ok(())
}

#[tokio::test]
async fn positional_io_serializes_with_stream_cursor() -> Result<()> {
    if std::env::var_os(CHILD).is_none() {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"ab")?;
        file.rewind()?;
        return run_child(file, tempfile::tempfile()?, "cursor").await;
    }
    let (vm, _thread) = crate::test::java25_thread().await?;
    let lock = vm.stdin().lock_owned().await;
    let mut buf = [0];
    let read = managed_files::read_at(&*vm, 0, &mut buf, 1);
    let mut read = std::pin::pin!(read);
    assert!(
        timeout(Duration::from_millis(100), &mut read)
            .await
            .is_err(),
        "read_at bypassed cursor lock"
    );
    drop(lock);
    assert_eq!(read.await?, 1);
    let lock = vm.stdout().lock_owned().await;
    let mut write = std::pin::pin!(managed_files::write_at(&*vm, 1, b"b", 1));
    assert!(
        timeout(Duration::from_millis(100), &mut write)
            .await
            .is_err()
    );
    drop(lock);
    assert_eq!(write.await?, 1);
    Ok(())
}

#[tokio::test]
async fn blocking_lock_rejects_redirected_stdin() -> Result<()> {
    let (_vm, thread, _) =
        crate::test::version_thread_with_stdio(ristretto_classloader::JAVA_17_VERSION, Vec::new())
            .await?;
    let fd = tests::make_stdio_fd(&thread, 0).await?;
    let params = Parameters::new(vec![
        fd,
        Value::Int(1),
        Value::Long(0),
        Value::Long(1),
        Value::Int(1),
    ]);
    crate::test::assert_stdio_io_exception("lock0", lock_0(thread, params).await);
    Ok(())
}

#[tokio::test]
async fn write_large_buffer_to_null_device() -> Result<()> {
    if std::env::var_os(CHILD).is_none() {
        return run_child(Stdio::null(), Stdio::null(), "null").await;
    }
    let (vm, thread) = crate::test::java25_thread().await?;
    let fd = tests::make_stdio_fd(&thread, 1).await?;
    let address = vm.native_memory().allocate(8192).expect("8 KiB");
    let params = Parameters::new(vec![fd, Value::Long(address), Value::Int(8192)]);
    #[cfg(unix)]
    assert_eq!(write_0(thread, params).await?, Some(Value::Int(8192)));
    #[cfg(windows)]
    {
        let _ = (thread, params);
        assert_eq!(managed_files::write(&*vm, 1, &[0; 8192]).await?, 8192);
    }
    Ok(())
}

#[tokio::test]
async fn append_transfer_never_overwrites_destination() -> Result<()> {
    let (vm, thread) = crate::test::java25_thread().await?;
    let src = vm.next_nio_fd();
    let dst = vm.next_nio_fd();
    let mut input = tempfile::tempfile()?;
    input.write_all(b"X")?;
    let mut output = tempfile::tempfile()?;
    output.write_all(b"old")?;
    output.rewind()?;
    vm.file_handles()
        .insert(
            i64::from(src),
            (tokio::fs::File::from_std(input), false).into(),
        )
        .await?;
    vm.file_handles()
        .insert(
            i64::from(dst),
            (tokio::fs::File::from_std(output), false).into(),
        )
        .await?;
    let params = Parameters::new(vec![
        tests::make_stdio_fd(&thread, src).await?,
        Value::Long(0),
        Value::Long(1),
        tests::make_stdio_fd(&thread, dst).await?,
        Value::Int(1),
    ]);
    let status = transfer_to_0(thread, params).await?;
    // The append flag lives in Java even when the OS file lacks O_APPEND.
    // Let Java perform its append-aware write through the destination channel.
    assert_eq!(status, Some(Value::Long(-6)));
    assert_eq!(
        managed_files::seek(&*vm, i64::from(dst), SeekFrom::Current(0)).await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn close_reports_deferred_flush_failure() -> Result<()> {
    struct BrokenFlush;
    impl Write for BrokenFlush {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("flush failed"))
        }
    }
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdout(Arc::new(tokio::sync::Mutex::new(BrokenFlush)))
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
    let fd = tests::make_stdio_fd(&thread, 1).await?;
    assert_eq!(managed_files::write(&*vm, 1, b"X").await?, 1);
    let result =
        crate::java::io::filedescriptor::close_0(thread, Parameters::new(vec![fd.clone()])).await;
    crate::test::assert_stdio_io_exception("close0", result);
    assert_eq!(file_descriptor_from_java_object(&vm, &fd)?, -1);
    Ok(())
}

#[cfg(not(target_os = "windows"))]
#[tokio::test]
async fn unix_dispatcher_close_reports_deferred_flush_failure() -> Result<()> {
    struct BrokenFlush;
    impl Write for BrokenFlush {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("flush failed"))
        }
    }
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdout(Arc::new(tokio::sync::Mutex::new(BrokenFlush)))
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
    let fd = tests::make_stdio_fd(&thread, 1).await?;
    assert_eq!(managed_files::write(&*vm, 1, b"X").await?, 1);
    let result =
        crate::sun::nio::ch::unixdispatcher::close_0(thread, Parameters::new(vec![fd])).await;
    crate::test::assert_stdio_io_exception("UnixDispatcher.close0", result);
    Ok(())
}

async fn signal_after_start<T: Thread + 'static>(thread: Arc<T>) -> Result<()> {
    tokio::time::sleep(Duration::from_millis(100)).await;
    let id = i64::try_from(thread.id())?;
    crate::sun::nio::ch::nativethread::signal(thread, Parameters::new(vec![Value::Long(id)]))?;
    Ok(())
}

#[cfg(windows)]
mod windows {
    use super::super::tests::make_stdio_fd;
    use super::*;

    #[tokio::test]
    async fn interrupt_gathering_pipe_write() -> Result<()> {
        let (reader, writer) = std::io::pipe()?;
        let config = ristretto_vm::ConfigurationBuilder::new()
            .stdout(Arc::new(tokio::sync::Mutex::new(writer)))
            .batch_compilation(false)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
        let fd = make_stdio_fd(&thread, 1).await?;
        let size = 1024 * 1024;
        let data = vm.native_memory().allocate(size).expect("data");
        let bytes = [usize::try_from(data)?.to_ne_bytes(), size.to_ne_bytes()].concat();
        let table = vm.native_memory().allocate(bytes.len()).expect("iovec");
        vm.native_memory().write_bytes(table, &bytes);
        let write = writev0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Long(table), Value::Int(1), Value::Int(0)]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(2), write),
            signal_after_start(thread)
        );
        signal?;
        drop(reader);
        assert_eq!(
            result.expect("gathering write ignored close")?,
            Some(Value::Long(-3))
        );
        Ok(())
    }

    #[tokio::test]
    async fn interrupt_conflicting_lock() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let file = tempfile::NamedTempFile::new()?;
            file.as_file().lock()?;
            return run_child(file.reopen()?, Stdio::inherit(), "lock").await;
        }
        let (_vm, thread) = crate::test::java25_thread().await?;
        let fd = make_stdio_fd(&thread, 0).await?;
        let lock = lock_0_windows(
            thread.clone(),
            Parameters::new(vec![
                fd,
                Value::Int(1),
                Value::Long(0),
                Value::Long(1),
                Value::Int(1),
            ]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(2), lock),
            signal_after_start(thread)
        );
        signal?;
        assert_eq!(result.expect("lock ignored close")?, Some(Value::Int(2)));
        Ok(())
    }
}

#[cfg(unix)]
mod unix {
    use super::super::tests::make_stdio_fd;
    use super::*;
    use crate::java::io::filedescriptor::get_append;
    use crate::java::nio::mapped_regions::MapMode;
    use crate::sun::nio::ch::unixfiledispatcherimpl;
    use std::fs::File;
    use std::io::{ErrorKind, Read};
    use std::os::fd::{AsFd, AsRawFd};
    async fn transfer(bytes: Vec<u8>, count: i64, append: bool) -> Result<()> {
        let (vm, thread, _) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            bytes.clone(),
        )
        .await?;
        let temp = tempfile::NamedTempFile::new()?;
        let dst = vm.next_nio_fd();
        let file = tokio::fs::File::from_std(temp.reopen()?);
        vm.file_handles()
            .insert(i64::from(dst), (file, append).into())
            .await?;
        let src_fd = make_stdio_fd(&thread, 0).await?;
        let dst_fd = make_stdio_fd(&thread, dst).await?;
        let mut total = 0;
        while total < bytes.len() {
            let result = transfer_from0(
                thread.clone(),
                Parameters::new(vec![
                    src_fd.clone(),
                    dst_fd.clone(),
                    Value::Long(i64::try_from(total)?),
                    Value::Long(count),
                    Value::from(append),
                ]),
            )
            .await?;
            let Some(Value::Long(n)) = result else {
                return Err(InternalError("expected transfer count".to_string()));
            };
            assert!(
                n > 0,
                "source exhausted with only {total} bytes transferred"
            );
            total += usize::try_from(n)?;
        }
        managed_files::sync_all(&*vm, i64::from(dst)).await?;
        assert_eq!(total, bytes.len());
        assert!(std::fs::read(temp.path())? == bytes);
        Ok(())
    }

    #[tokio::test]
    async fn maximum_transfer_count() -> Result<()> {
        // An infallible allocation for Long.MAX_VALUE aborts the process.
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "transfer").await;
        }
        transfer(vec![42], i64::MAX, false).await
    }

    #[tokio::test]
    async fn append_transfer_preserves_unwritten_bytes() -> Result<()> {
        let bytes: Vec<_> = (0..=u8::MAX).cycle().take(4 * 1024 * 1024).collect();
        transfer(bytes, 4 * 1024 * 1024, true).await
    }

    #[expect(unsafe_code)]
    fn nonblocking(file: &File, enabled: bool) -> std::io::Result<()> {
        // SAFETY: both fcntl commands take integer arguments on this open pipe.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        let flags = if enabled {
            flags | libc::O_NONBLOCK
        } else {
            flags & !libc::O_NONBLOCK
        };
        // SAFETY: F_SETFL takes integer flags for this open pipe.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    #[tokio::test]
    async fn nonblocking_stdin() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (reader, _writer) = std::io::pipe()?;
            return run_child(reader, Stdio::inherit(), "input").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let fd = make_stdio_fd(&thread, 0).await?;
        let address = vm.native_memory().allocate(1).expect("one byte");
        nonblocking(
            &File::from(std::io::stdin().as_fd().try_clone_to_owned()?),
            true,
        )?;
        let read = unixfiledispatcherimpl::read_0(
            thread,
            Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]),
        );
        let result = timeout(Duration::from_secs(1), read)
            .await
            .expect("O_NONBLOCK read waited")?;
        assert_eq!(Some(Value::Int(-2)), result);
        assert_eq!(
            managed_files::read(&*vm, 0, &mut [0])
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::WouldBlock
        );
        Ok(())
    }

    async fn pipe_output(interrupt: bool, gather: bool) -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (reader, writer) = std::io::pipe()?;
            return run_child(reader, writer, "output").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let fd = make_stdio_fd(&thread, 1).await?;
        let address = vm.native_memory().allocate(1).expect("one byte");
        vm.native_memory().write_bytes(address, b"X");
        let iov = vm.native_memory().allocate(16).expect("iovec");
        vm.native_memory()
            .write_bytes(iov, &[address.to_ne_bytes(), 1i64.to_ne_bytes()].concat());
        let mut input = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        let mut output = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
        nonblocking(&input, true)?;
        fill(&mut output)?;
        if interrupt {
            nonblocking(&output, false)?;
        }
        let write = || async {
            let params = Parameters::new(vec![
                fd.clone(),
                Value::Long(if gather { iov } else { address }),
                Value::Int(1),
            ]);
            if gather {
                unixfiledispatcherimpl::writev_0(thread.clone(), params).await
            } else {
                write_0(thread.clone(), params).await
            }
        };
        let result = if interrupt {
            let (result, signal) = tokio::join!(
                timeout(Duration::from_secs(1), write()),
                signal_after_start(thread.clone())
            );
            signal?;
            result
        } else {
            timeout(Duration::from_secs(1), write()).await
        };
        // Drain even on timeout so a broken implementation can shut down its runtime.
        let mut buf = [0; 8192];
        while let Ok(n) = input.read(&mut buf) {
            assert_ne!(n, 0);
        }
        let result = result.expect("signal did not interrupt full-pipe write")?;
        if interrupt {
            assert_eq!(
                result,
                Some(if gather {
                    Value::Long(-3)
                } else {
                    Value::Int(-3)
                })
            );
        } else {
            assert_eq!(result, Some(Value::Int(-2)));
            assert_eq!(write().await?, Some(Value::Int(1)));
            assert_eq!(input.read(&mut buf)?, 1, "retry duplicated buffered output");
            assert_eq!(buf[0], b'X');
        }
        Ok(())
    }

    #[tokio::test]
    async fn interrupt_full_stdout() -> Result<()> {
        pipe_output(true, false).await
    }

    #[tokio::test]
    async fn interrupt_full_stdout_gathering() -> Result<()> {
        pipe_output(true, true).await
    }

    #[tokio::test]
    async fn retry_nonblocking_stdout() -> Result<()> {
        pipe_output(false, false).await
    }

    #[tokio::test]
    async fn inherited_append_flag() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let temp = tempfile::NamedTempFile::new()?;
            let file = File::options().append(true).open(temp.path())?;
            return run_child(Stdio::null(), file, "append").await;
        }
        let (_vm, thread) = crate::test::java25_thread().await?;
        assert_eq!(
            get_append(thread, Parameters::new(vec![Value::Int(1)])).await?,
            Some(Value::from(true))
        );
        Ok(())
    }

    #[expect(unsafe_code)]
    fn record_lock(fd: i32, command: i32) -> std::io::Result<i64> {
        // SAFETY: flock is a C record, initialized with a one-byte lock at offset 0.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = i64::from(libc::F_WRLCK)
            .try_into()
            .map_err(std::io::Error::other)?;
        lock.l_whence = libc::SEEK_SET.try_into().map_err(std::io::Error::other)?;
        lock.l_len = 1;
        // SAFETY: callers supply F_GETLK or F_SETLK with a valid flock pointer.
        if unsafe { libc::fcntl(fd, command, &raw mut lock) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(i64::from(lock.l_type))
    }

    #[tokio::test]
    async fn interrupt_conflicting_lock() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let file = tempfile::tempfile()?;
            record_lock(file.as_raw_fd(), libc::F_SETLK)?;
            let result = run_child(file.try_clone()?, Stdio::inherit(), "lock").await;
            drop(file);
            return result;
        }
        let (_vm, thread) = crate::test::java25_thread().await?;
        let fd = make_stdio_fd(&thread, 0).await?;
        let lock = unixfiledispatcherimpl::lock_0(
            thread.clone(),
            Parameters::new(vec![
                fd,
                Value::Int(1),
                Value::Long(0),
                Value::Long(1),
                Value::Int(1),
            ]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(1), lock),
            signal_after_start(thread)
        );
        signal?;
        assert_eq!(
            result.expect("signal did not interrupt lock")?,
            Some(Value::Int(2))
        );
        Ok(())
    }

    #[tokio::test]
    async fn mapping_stdin_preserves_record_lock() -> Result<()> {
        match std::env::var(CHILD).as_deref() {
            Ok("probe") => {
                assert_eq!(record_lock(0, libc::F_GETLK)?, i64::from(libc::F_RDLCK));
                return Ok(());
            }
            Ok("mapping") => {}
            _ => {
                let mut file = tempfile::tempfile()?;
                file.write_all(b"abcd")?;
                return run_child(file, Stdio::inherit(), "mapping").await;
            }
        }
        let (vm, _thread) = crate::test::java25_thread().await?;
        assert_eq!(
            managed_files::lock_range(&*vm, 0, 0, 1, true, false).await?,
            0
        );
        let regions = MappedRegions::new();
        let address = regions
            .map_file(&*vm, 0, MapMode::ReadOnly, 0, 1, None, None)
            .await?;
        run_child(Stdio::inherit(), Stdio::inherit(), "probe").await?;
        regions.unmap(&*vm, address, 1).await;
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_redirected_pipe_releases_reader() -> Result<()> {
        check_pipe_read(false).await
    }

    #[tokio::test]
    async fn interrupted_erased_pipe_releases_reader() -> Result<()> {
        check_pipe_read(true).await
    }

    async fn check_pipe_read(erased: bool) -> Result<()> {
        let (reader, mut writer) = std::io::pipe()?;
        let input = Arc::new(tokio::sync::Mutex::new(reader));
        let builder = ristretto_vm::ConfigurationBuilder::new()
            .java_version(ristretto_classloader::JAVA_25_VERSION)
            .batch_compilation(false);
        let config = if erased {
            let reader: Arc<tokio::sync::Mutex<dyn Read + Send + Sync>> = input.clone();
            builder.stdin(reader)
        } else {
            builder.stdin(input.clone())
        }
        .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
        let fd = make_stdio_fd(&thread, 0).await?;
        let address = vm.native_memory().allocate(1).expect("one byte");
        let read = unixfiledispatcherimpl::read_0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(2), read),
            signal_after_start(thread)
        );
        signal?;
        assert_eq!(
            result.expect("signal did not interrupt redirected read")?,
            Some(Value::Int(-3))
        );
        let mut reader = timeout(Duration::from_secs(1), input.lock())
            .await
            .expect("abandoned worker still owns input");
        writer.write_all(b"X")?;
        let mut buf = [0];
        reader.read_exact(&mut buf)?;
        assert_eq!(&buf, b"X");
        Ok(())
    }

    fn fill(output: &mut File) -> Result<()> {
        nonblocking(output, true)?;
        for chunk in [&[0; 4096][..], &[0][..]] {
            loop {
                match output.write(chunk) {
                    Ok(n) => assert!(n > 0),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }

        Ok(())
    }

    #[tokio::test]
    async fn interrupted_redirected_write_releases_pipe() -> Result<()> {
        let (reader, writer) = std::io::pipe()?;
        let mut input = File::from(reader.as_fd().try_clone_to_owned()?);
        let mut output = File::from(writer.as_fd().try_clone_to_owned()?);
        fill(&mut output)?;
        nonblocking(&output, false)?;
        let writer: Arc<tokio::sync::Mutex<dyn Write + Send + Sync>> =
            Arc::new(tokio::sync::Mutex::new(output));
        let config = ristretto_vm::ConfigurationBuilder::new()
            .stdout(writer.clone())
            .batch_compilation(false)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
        let fd = make_stdio_fd(&thread, 1).await?;
        let address = vm.native_memory().allocate(1).expect("one byte");
        vm.native_memory().write_bytes(address, b"X");
        let write = write_0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(2), write),
            signal_after_start(thread)
        );
        signal?;
        assert_eq!(result.expect("write did not stop")?, Some(Value::Int(-3)));
        let _guard = timeout(Duration::from_secs(1), writer.lock())
            .await
            .expect("abandoned writer still holds the pipe");
        nonblocking(&input, true)?;
        let mut buf = [0; 8192];
        while let Ok(n) = input.read(&mut buf) {
            assert!(n > 0 && !buf.contains(&b'X'));
        }
        Ok(())
    }

    #[tokio::test]
    async fn configured_socket_read_timeout() -> Result<()> {
        let (input, _peer) = std::os::unix::net::UnixStream::pair()?;
        input.set_read_timeout(Some(Duration::from_millis(40)))?;
        let config = ristretto_vm::ConfigurationBuilder::new()
            .stdin(Arc::new(tokio::sync::Mutex::new(input)))
            .batch_compilation(false)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let error = timeout(
            Duration::from_secs(1),
            managed_files::read(&*vm, 0, &mut [0]),
        )
        .await
        .expect("configured read deadline ignored")
        .expect_err("empty socket");
        assert!(matches!(
            error.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut
        ));
        Ok(())
    }

    #[tokio::test]
    async fn pipe_position_does_not_wait_for_writer() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (_input, output) = std::io::pipe()?;
            return run_child(Stdio::null(), output, "seek").await;
        }
        let (vm, _thread) = crate::test::java25_thread().await?;
        let _guard = vm.stdout().lock_owned().await;
        let result = timeout(
            Duration::from_secs(1),
            managed_files::seek(&*vm, 1, SeekFrom::Current(0)),
        )
        .await
        .expect("seek waited behind pipe writer");
        assert_eq!(
            result.expect_err("illegal seek").raw_os_error(),
            Some(libc::ESPIPE)
        );
        Ok(())
    }

    #[tokio::test]
    async fn transfer_to_full_nonblocking_output() -> Result<()> {
        transfer_to_pipe(false).await
    }

    #[tokio::test]
    async fn transfer_destination_close_is_not_retryable() -> Result<()> {
        transfer_to_pipe(true).await
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn transfer_close_with_no_available_wake_signal() -> Result<()> {
        extern "C" fn handler(_: i32) {}
        if std::env::var_os(CHILD).is_some() {
            for signal in [libc::SIGURG, libc::SIGWINCH, libc::SIGCHLD, libc::SIGCONT] {
                // SAFETY: only this child installs the signal-safe handler.
                unsafe {
                    libc::signal(signal, handler as *const () as usize);
                }
            }
        }
        transfer_to_pipe(true).await
    }

    async fn transfer_to_pipe(close: bool) -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (input, output) = std::io::pipe()?;
            return run_child(input, output, "transfer_to").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let mut file = tempfile::tempfile()?;
        file.set_len(16384)?;
        file.rewind()?;
        let src = vm.next_nio_fd();
        vm.file_handles()
            .insert(
                i64::from(src),
                (tokio::fs::File::from_std(file), false).into(),
            )
            .await?;
        let src_fd = make_stdio_fd(&thread, src).await?;
        let dst_fd = make_stdio_fd(&thread, 1).await?;
        let mut output = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
        fill(&mut output)?;
        let params = Parameters::new(vec![
            src_fd,
            Value::Long(0),
            Value::Long(16384),
            dst_fd,
            Value::Int(0),
        ]);
        let result = if close {
            nonblocking(&output, false)?;
            let (result, signal) = tokio::join!(
                timeout(
                    Duration::from_secs(2),
                    transfer_to_0(thread.clone(), params)
                ),
                signal_after_start(thread)
            );
            signal?;
            result.expect("transfer did not observe destination close")?
        } else {
            transfer_to_0(thread, params).await?
        };
        let mut input = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        nonblocking(&input, true)?;
        while let Ok(n) = input.read(&mut [0; 8192]) {
            assert_ne!(n, 0);
        }
        assert_eq!(
            result,
            Some(Value::Long(-2)),
            "mapped fallback retries a zero-progress write forever"
        );
        Ok(())
    }

    #[tokio::test]
    async fn inherited_socket_read_timeout() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (input, _peer) = std::os::unix::net::UnixStream::pair()?;
            input.set_read_timeout(Some(Duration::from_millis(40)))?;
            let fd = std::os::fd::OwnedFd::from(input);
            return run_child(fd, Stdio::inherit(), "socket").await;
        }
        let (vm, _thread) = crate::test::java25_thread().await?;
        let err = timeout(
            Duration::from_secs(1),
            managed_files::read(&*vm, 0, &mut [0]),
        )
        .await
        .expect("host socket timeout ignored")
        .expect_err("empty socket");
        assert!(matches!(
            err.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut
        ));
        Ok(())
    }

    #[tokio::test]
    async fn pipe_force_does_not_wait_for_writer() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (_input, output) = std::io::pipe()?;
            return run_child(Stdio::null(), output, "force").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let fd = make_stdio_fd(&thread, 1).await?;
        let _guard = vm.stdout().lock_owned().await;
        let force =
            unixfiledispatcherimpl::force_0(thread, Parameters::new(vec![fd, Value::Int(1)]));
        let result = timeout(Duration::from_secs(1), force)
            .await
            .expect("force waited behind pipe writer");
        crate::test::assert_stdio_io_exception("force0", result);
        Ok(())
    }

    #[tokio::test]
    async fn redirected_force_can_be_interrupted() -> Result<()> {
        let (vm, thread, _) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        let fd = make_stdio_fd(&thread, 1).await?;
        let _guard = vm.stdout().lock_owned().await;
        let force = unixfiledispatcherimpl::force_0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Int(1)]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(1), force),
            signal_after_start(thread)
        );
        signal?;
        assert_eq!(
            result.expect("force did not observe close")?,
            Some(Value::Int(-3))
        );
        Ok(())
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn ignored_and_masked_wake_signals() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "ignored").await;
        }
        // SAFETY: only this subprocess changes dispositions and the new
        // worker pool inherits the calling thread's mask.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            for number in [libc::SIGURG, libc::SIGWINCH] {
                libc::signal(number, libc::SIG_IGN);
                libc::sigaddset(&raw mut set, number);
            }
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
        }
        check_pipe_read(true).await?;
        for number in [libc::SIGURG, libc::SIGWINCH] {
            // SAFETY: query the current disposition into a valid sigaction.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            assert_eq!(
                // SAFETY: no new handler is installed.
                unsafe { libc::sigaction(number, std::ptr::null(), &raw mut action) },
                0
            );
            assert_eq!(action.sa_sigaction, libc::SIG_IGN);
        }
        Ok(())
    }

    #[tokio::test]
    async fn partial_pipe_accepts_short_write_without_pollout() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (input, output) = std::io::pipe()?;
            return run_child(input, output, "partial").await;
        }
        let (vm, _thread) = crate::test::java25_thread().await?;
        let mut output = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
        nonblocking(&output, true)?;
        while crate::sun::nio::ch::net::poll::poll_once(1, libc::POLLOUT, 0)? != 0 {
            output.write_all(&[0; 256])?;
        }
        // The pipe has room for a byte, but not a whole atomic pipe write.
        output.write_all(b"x")?;
        nonblocking(&output, false)?;
        let result = timeout(Duration::from_secs(1), managed_files::write(&*vm, 1, b"X")).await;
        let mut input = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        nonblocking(&input, true)?;
        while let Ok(n) = input.read(&mut [0; 8192]) {
            assert_ne!(n, 0);
        }
        assert_eq!(result.expect("one-byte write waited for POLLOUT")?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn buffered_flush_does_not_hold_up_channel_close() -> Result<()> {
        let (reader, writer) = std::io::pipe()?;
        let mut input = File::from(reader.as_fd().try_clone_to_owned()?);
        let mut output = File::from(writer.as_fd().try_clone_to_owned()?);
        fill(&mut output)?;
        nonblocking(&output, false)?;
        let writer = Arc::new(tokio::sync::Mutex::new(std::io::BufWriter::new(output)));
        let config = ristretto_vm::ConfigurationBuilder::new()
            .stdout(writer.clone())
            .batch_compilation(false)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
        let fd = make_stdio_fd(&thread, 1).await?;
        let address = vm.native_memory().allocate(1).expect("byte");
        vm.native_memory().write_bytes(address, b"X");
        let write = write_0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(1), write),
            signal_after_start(thread)
        );
        signal?;
        // The writer accepted the byte. A buffered flush may retry EINTR,
        // but channel close must not depend on the reader draining this pipe.
        nonblocking(&input, true)?;
        let mut bytes = Vec::new();
        let mut drain = || -> std::io::Result<()> {
            match std::io::copy(&mut input, &mut bytes) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(()),
                result => result.map(|_| ()),
            }
        };
        drain()?;
        writer.lock().await.flush()?;
        drain()?;
        assert_eq!(
            result.expect("buffered flush ignored channel signal")?,
            Some(Value::Int(1))
        );
        assert_eq!(bytes.pop(), Some(b'X'));
        assert!(bytes.iter().all(|&byte| byte == 0));
        Ok(())
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn owned_signals_do_not_disable_memory_streams() -> Result<()> {
        extern "C" fn handler(_: i32) {}
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "handlers").await;
        }
        let (vm, thread, (output, _)) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            vec![42],
        )
        .await?;
        for signal in [libc::SIGURG, libc::SIGWINCH, libc::SIGCHLD, libc::SIGCONT] {
            // SAFETY: only the isolated test process installs this signal-safe no-op.
            unsafe {
                libc::signal(signal, handler as *const () as usize);
            }
        }
        let address = vm.native_memory().allocate(1).expect("byte");
        let input = make_stdio_fd(&thread, 0).await?;
        let out = make_stdio_fd(&thread, 1).await?;
        let params = |fd| Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]);
        assert_eq!(
            read_0(thread.clone(), params(input)).await?,
            Some(Value::Int(1))
        );
        assert_eq!(write_0(thread, params(out)).await?, Some(Value::Int(1)));
        assert_eq!(*output.lock().await, vec![42]);
        Ok(())
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn managed_file_does_not_capture_configured_stdout() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "reuse").await;
        }
        let (vm, _thread, (output, _)) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        let temp = tempfile::NamedTempFile::new()?;
        let saved = std::io::stdout().as_fd().try_clone_to_owned()?;
        // SAFETY: this subprocess owns its stdout and restores it below.
        assert_eq!(unsafe { libc::close(1) }, 0);
        let fd = managed_files::open_path(
            vm.file_handles(),
            vm.resource_manager(),
            temp.path(),
            libc::O_RDWR,
            0,
        )
        .await?;
        managed_files::write_all(&*vm, 1, b"stream").await?;
        managed_files::write_all(&*vm, fd, b"file").await?;
        managed_files::close(vm.file_handles(), fd).await;
        // SAFETY: saved remains live for the entire dup2 call.
        assert_eq!(unsafe { libc::dup2(saved.as_raw_fd(), 1) }, 1);
        assert_eq!(*output.lock().await, b"stream");
        assert_eq!(std::fs::read(temp.path())?, b"file");
        assert!(fd > 2);
        Ok(())
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn owned_signals_allow_pipe_cancellation() -> Result<()> {
        extern "C" fn handler(_: i32) {}
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "owned").await;
        }
        for signal in [libc::SIGURG, libc::SIGWINCH, libc::SIGCHLD] {
            // SAFETY: only the isolated test process installs this signal-safe no-op.
            unsafe {
                libc::signal(signal, handler as *const () as usize);
            }
        }
        check_pipe_read(true).await
    }

    #[tokio::test]
    async fn transfer_keeps_source_locked() -> Result<()> {
        if let Some(path) = std::env::var_os(CHILD) {
            let file = File::open(path)?;
            assert_eq!(
                record_lock(file.as_raw_fd(), libc::F_GETLK)?,
                i64::from(libc::F_RDLCK)
            );
            return Ok(());
        }
        let (vm, thread, (output, _)) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(b"X")?;
        let src = i64::from(file.as_file().as_raw_fd());
        let (input, path) = file.into_parts();
        vm.file_handles()
            .insert(src, (tokio::fs::File::from_std(input), false).into())
            .await?;
        assert_eq!(
            managed_files::lock_range(&*vm, src, 0, 1, true, false).await?,
            0
        );
        let args = Parameters::new(vec![
            make_stdio_fd(&thread, i32::try_from(src)?).await?,
            Value::Long(0),
            Value::Long(1),
            make_stdio_fd(&thread, 1).await?,
            Value::Int(0),
        ]);
        assert_eq!(transfer_to_0(thread, args).await?, Some(Value::Long(1)));
        assert_eq!(*output.lock().await, b"X");
        run_child(Stdio::null(), Stdio::inherit(), &path.to_string_lossy()).await?;
        Ok(())
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn inherited_descriptors_reserve_stdio() -> Result<()> {
        use crate::sun::nio::ch::inheritedchannel;
        use ristretto_types::JavaObject;
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "inherited").await;
        }
        let (vm, thread, (output, _)) = crate::test::version_thread_with_stdio(
            ristretto_classloader::JAVA_25_VERSION,
            Vec::new(),
        )
        .await?;
        let path = "/dev/null".to_object(&*thread).await?;
        let saved = std::io::stdout().as_fd().try_clone_to_owned()?;
        // SAFETY: this child owns stdout and restores it before returning.
        assert_eq!(unsafe { libc::close(1) }, 0);
        let fd = inheritedchannel::open_0(
            thread.clone(),
            Parameters::new(vec![path, Value::Int(libc::O_RDWR)]),
        )
        .await?
        .expect("devnull")
        .as_i32()?;
        managed_files::write_all(&*vm, 1, b"stream").await?;
        managed_files::close(vm.file_handles(), i64::from(fd)).await;
        let duplicate = inheritedchannel::dup(thread, Parameters::new(vec![Value::Int(0)]))
            .await?
            .expect("dup")
            .as_i32()?;
        managed_files::close(vm.file_handles(), i64::from(duplicate)).await;
        // SAFETY: saved is still live and this process owns its stdout.
        assert_eq!(unsafe { libc::dup2(saved.as_raw_fd(), 1) }, 1);
        assert_eq!(*output.lock().await, b"stream");
        assert!(fd > 2 && duplicate > 2);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[expect(unsafe_code)]
    async fn watch_service_reserves_stdio() -> Result<()> {
        use crate::sun::nio::fs::linuxwatchservice;
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "watch").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let saved = std::io::stdout().as_fd().try_clone_to_owned()?;
        // SAFETY: this child owns stdout and restores it before returning.
        assert_eq!(unsafe { libc::close(1) }, 0);
        let fd = linuxwatchservice::inotify_init(thread, Parameters::default())
            .await?
            .expect("watch")
            .as_i32()?;
        managed_files::close(vm.file_handles(), i64::from(fd)).await;
        // SAFETY: saved is still live and this process owns its stdout.
        assert_eq!(unsafe { libc::dup2(saved.as_raw_fd(), 1) }, 1);
        assert!(fd > 2, "watch service took fd {fd}");
        Ok(())
    }

    #[tokio::test]
    async fn implicit_flush_can_be_interrupted() -> Result<()> {
        let (reader, writer) = std::io::pipe()?;
        let mut input = File::from(reader.as_fd().try_clone_to_owned()?);
        let mut output = File::from(writer.as_fd().try_clone_to_owned()?);
        fill(&mut output)?;
        nonblocking(&output, false)?;
        let mut buffered = std::io::BufWriter::with_capacity(4, output);
        buffered.write_all(b"old")?;
        let writer = Arc::new(tokio::sync::Mutex::new(buffered));
        let config = ristretto_vm::ConfigurationBuilder::new()
            .stdout(writer.clone())
            .batch_compilation(false)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
        let fd = make_stdio_fd(&thread, 1).await?;
        let address = vm.native_memory().allocate(3).expect("bytes");
        vm.native_memory().write_bytes(address, b"NEW");
        let write = write_0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Long(address), Value::Int(3)]),
        );
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(1), write),
            signal_after_start(thread)
        );
        signal?;
        nonblocking(&input, true)?;
        let mut bytes = Vec::new();
        let mut drain = || -> std::io::Result<()> {
            match std::io::copy(&mut input, &mut bytes) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(()),
                result => result.map(|_| ()),
            }
        };
        drain()?;
        writer.lock().await.flush()?;
        drain()?;
        assert_eq!(
            result.expect("blocked during implicit flush")?,
            Some(Value::Int(-3))
        );
        assert!(bytes.ends_with(b"old"), "cancelled bytes reached the pipe");
        Ok(())
    }

    #[tokio::test]
    async fn positioned_io_waits_for_pending_writes() -> Result<()> {
        use std::os::fd::OwnedFd;
        use std::os::unix::fs::FileExt;
        let (vm, _thread) = crate::test::java25_thread().await?;
        for read in [true, false] {
            // Hold a Tokio write in flight deterministically. The positional
            // syscall must wait even when the OS will reject the operation.
            let (input, output) = std::io::pipe()?;
            let mut input = File::from(OwnedFd::from(input));
            let mut output = File::from(OwnedFd::from(output));
            // Some hosts reject pread on a write-only pipe with EBADF, others with ESPIPE.
            let expected = if read {
                output.read_at(&mut [0], 0)
            } else {
                output.write_at(b"B", 0)
            }
            .expect_err("positional pipe syscall")
            .raw_os_error();
            fill(&mut output)?;
            nonblocking(&output, false)?;
            let fd = i64::from(output.as_raw_fd());
            let file = tokio::fs::File::from_std(output);
            vm.file_handles().insert(fd, (file, false).into()).await?;
            assert_eq!(managed_files::write(&*vm, fd, b"A").await?, 1);
            let mut positioned = std::pin::pin!(async {
                if read {
                    managed_files::read_at(&*vm, fd, &mut [0], 0).await
                } else {
                    managed_files::write_at(&*vm, fd, b"B", 0).await
                }
            });
            let result = timeout(Duration::from_millis(100), &mut positioned).await;
            nonblocking(&input, true)?;
            let mut drain = [0; 8192];
            while let Ok(n) = input.read(&mut drain) {
                assert_ne!(n, 0);
            }
            assert!(
                result.is_err(),
                "positional I/O overtook pending write: {result:?}"
            );
            assert_eq!(positioned.await.expect_err("pipe").raw_os_error(), expected);
            managed_files::close(vm.file_handles(), fd).await;
        }
        Ok(())
    }
    #[tokio::test]
    #[expect(unsafe_code)]
    async fn owned_signals_do_not_disable_host_files() -> Result<()> {
        extern "C" fn handler(_: i32) {}
        if std::env::var_os(CHILD).is_none() {
            let mut file = tempfile::tempfile()?;
            file.write_all(b"Q")?;
            file.rewind()?;
            return run_child(file, tempfile::tempfile()?, "owned-files").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        for signal in [libc::SIGURG, libc::SIGWINCH, libc::SIGCHLD, libc::SIGCONT] {
            // SAFETY: this child installs a signal-safe no-op for the duration of the test.
            unsafe {
                libc::signal(signal, handler as *const () as usize);
            }
        }
        let address = vm.native_memory().allocate(1).expect("byte");
        let stdin = make_stdio_fd(&thread, 0).await?;
        let stdout = make_stdio_fd(&thread, 1).await?;
        let params = |fd| Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]);
        let read = read_0(thread.clone(), params(stdin)).await;
        let write = write_0(thread, params(stdout)).await;
        assert_eq!(read?, Some(Value::Int(1)));
        assert_eq!(vm.native_memory().read_bytes(address, 1), b"Q");
        assert_eq!(write?, Some(Value::Int(1)));
        Ok(())
    }

    #[tokio::test]
    async fn transfer_to_reused_destination_java21() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let src = vm.next_nio_fd();
        let dst = vm.next_nio_fd();
        let mut file = tempfile::tempfile()?;
        file.write_all(b"original")?;
        for (fd, file) in [(src, file), (dst, tempfile::tempfile()?)] {
            vm.file_handles()
                .insert(
                    i64::from(fd),
                    (tokio::fs::File::from_std(file), false).into(),
                )
                .await?;
        }
        let guard = vm
            .file_handles()
            .get_mut(&i64::from(src))
            .await
            .expect("source");
        let destination = make_stdio_fd(&thread, dst).await?;
        let args = Parameters::new(vec![
            make_stdio_fd(&thread, src).await?,
            Value::Long(0),
            Value::Long(8),
            destination.clone(),
            Value::Int(0),
        ]);
        let mut transfer = std::pin::pin!(transfer_to_0(thread.clone(), args));
        // Let transferTo resolve the destination before the source read stalls.
        assert!(
            timeout(Duration::from_millis(100), &mut transfer)
                .await
                .is_err()
        );
        crate::java::io::filedescriptor::close_0(thread, Parameters::new(vec![destination]))
            .await?;
        let replacement = tempfile::NamedTempFile::new()?;
        let file = tokio::fs::File::from_std(replacement.reopen()?);
        vm.file_handles()
            .insert(i64::from(dst), (file, false).into())
            .await?;
        drop(guard);
        let result = transfer.await;
        managed_files::sync_all(&*vm, i64::from(dst)).await?;
        assert_eq!(std::fs::read(replacement.path())?, b"");
        let Err(ristretto_types::Error::Throwable(exception)) = result else {
            panic!("expected AsynchronousCloseException: {result:?}");
        };
        assert_eq!(
            exception.as_object_ref()?.class().name(),
            "java/nio/channels/AsynchronousCloseException"
        );
        Ok(())
    }

    #[tokio::test]
    async fn release_pending_lock_prevents_late_acquisition() -> Result<()> {
        match std::env::var(CHILD).as_deref() {
            Ok("holder") => {
                record_lock(0, libc::F_SETLK)?;
                tokio::time::sleep(Duration::from_secs(15)).await;
                return Ok(());
            }
            Ok("probe") => {
                assert_eq!(record_lock(0, libc::F_GETLK)?, i64::from(libc::F_UNLCK));
                return Ok(());
            }
            Ok("acquire") => {}
            _ => return run_child(tempfile::tempfile()?, Stdio::inherit(), "acquire").await,
        }
        let (_vm, thread) = crate::test::java25_thread().await?;
        let mut holder = Command::new(std::env::current_exe()?)
            .args(["--exact", std::thread::current().name().expect("test name")])
            .env(CHILD, "holder")
            .stdin(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        timeout(Duration::from_secs(5), async {
            while record_lock(0, libc::F_GETLK)? != i64::from(libc::F_WRLCK) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, std::io::Error>(())
        })
        .await
        .expect("holder didn't acquire lock")?;
        let fd = make_stdio_fd(&thread, 0).await?;
        let params = Parameters::new(vec![
            fd.clone(),
            Value::Int(1),
            Value::Long(0),
            Value::Long(1),
            Value::Int(1),
        ]);
        let mut lock = std::pin::pin!(unixfiledispatcherimpl::lock_0(thread.clone(), params));
        assert!(
            timeout(Duration::from_millis(100), &mut lock)
                .await
                .is_err()
        );
        // implCloseChannel releases its registered lock before signalling the
        // waiting thread. Let the competing process exit during this window.
        unixfiledispatcherimpl::release_0(
            thread.clone(),
            Parameters::new(vec![fd, Value::Long(0), Value::Long(1)]),
        )
        .await?;
        holder.kill().await?;
        let (result, signal) = tokio::join!(
            timeout(Duration::from_secs(2), lock),
            signal_after_start(thread)
        );
        signal?;
        run_child(Stdio::inherit(), Stdio::inherit(), "probe").await?;
        assert_eq!(result.expect("lock did not stop")?, Some(Value::Int(2)));
        Ok(())
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn inherited_socket_close_without_signals() -> Result<()> {
        extern "C" fn handler(_: i32) {}
        if std::env::var_os(CHILD).is_none() {
            let (input, peer) = std::os::unix::net::UnixStream::pair()?;
            return run_child(
                std::os::fd::OwnedFd::from(input),
                std::os::fd::OwnedFd::from(peer),
                "socket-close",
            )
            .await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        for number in [libc::SIGURG, libc::SIGWINCH, libc::SIGCHLD, libc::SIGCONT] {
            // SAFETY: only this child installs the signal-safe handler.
            unsafe {
                libc::signal(number, handler as *const () as usize);
            }
        }
        // The test runner prints its progress to stdout, the peer socket.
        let mut input = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        nonblocking(&input, true)?;
        while let Ok(n) = input.read(&mut [0; 1024]) {
            assert!(n > 0);
        }
        nonblocking(&input, false)?;
        let address = vm.native_memory().allocate(1).expect("byte");
        let params = Parameters::new(vec![
            make_stdio_fd(&thread, 0).await?,
            Value::Long(address),
            Value::Int(1),
        ]);
        let (outcome, signal) = tokio::join!(
            timeout(Duration::from_secs(2), read_0(thread.clone(), params)),
            signal_after_start(thread)
        );
        signal?;
        let mut peer = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
        peer.write_all(b"X")?;
        assert_eq!(
            outcome.expect("socket read ignored close")?,
            Some(Value::Int(-3))
        );
        assert_eq!(managed_files::read(&*vm, 0, &mut [0]).await?, 1);
        Ok(())
    }

    #[tokio::test]
    async fn transfer_from_rejects_busy_pipe_destination() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (_input, output) = std::io::pipe()?;
            return run_child(Stdio::null(), output, "busy-pipe").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let src = vm.next_nio_fd();
        let mut file = tempfile::tempfile()?;
        file.write_all(b"X")?;
        file.rewind()?;
        vm.file_handles()
            .insert(
                i64::from(src),
                (tokio::fs::File::from_std(file), false).into(),
            )
            .await?;
        let _guard = vm.stdout().lock_owned().await;
        let params = Parameters::new(vec![
            make_stdio_fd(&thread, src).await?,
            make_stdio_fd(&thread, 1).await?,
            Value::Long(0),
            Value::Long(1),
            Value::from(false),
        ]);
        let result = timeout(Duration::from_secs(1), transfer_from0(thread, params))
            .await
            .expect("positional transfer waited for pipe writer");
        crate::test::assert_stdio_io_exception("transferFrom", result);
        assert_eq!(
            managed_files::seek(&*vm, i64::from(src), SeekFrom::Current(0)).await?,
            0
        );
        Ok(())
    }

    #[tokio::test]
    async fn transfer_from_observes_destination_close() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), tempfile::tempfile()?, "busy-file").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let src = vm.next_nio_fd();
        let mut file = tempfile::tempfile()?;
        file.write_all(b"X")?;
        file.rewind()?;
        vm.file_handles()
            .insert(
                i64::from(src),
                (tokio::fs::File::from_std(file), false).into(),
            )
            .await?;
        let _guard = vm.stdout().lock_owned().await;
        let params = Parameters::new(vec![
            make_stdio_fd(&thread, src).await?,
            make_stdio_fd(&thread, 1).await?,
            Value::Long(0),
            Value::Long(1),
            Value::from(false),
        ]);
        let (result, signal) = tokio::join!(
            timeout(
                Duration::from_secs(2),
                transfer_from0(thread.clone(), params)
            ),
            signal_after_start(thread)
        );
        signal?;
        assert_eq!(
            result.expect("transfer did not observe destination close")?,
            Some(Value::Long(-3))
        );
        assert_eq!(
            managed_files::seek(&*vm, i64::from(src), SeekFrom::Current(0)).await?,
            0
        );
        Ok(())
    }

    #[tokio::test]
    async fn pipe_truncate_does_not_wait_for_writer() -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let (_input, output) = std::io::pipe()?;
            return run_child(Stdio::null(), output, "truncate").await;
        }
        let (vm, thread) = crate::test::java25_thread().await?;
        let fd = make_stdio_fd(&thread, 1).await?;
        let _guard = vm.stdout().lock_owned().await;
        let truncate =
            unixfiledispatcherimpl::truncate_0(thread, Parameters::new(vec![fd, Value::Long(0)]));
        let result = timeout(Duration::from_secs(1), truncate)
            .await
            .expect("truncate waited behind pipe writer");
        crate::test::assert_stdio_io_exception("truncate0", result);
        Ok(())
    }

    #[tokio::test]
    async fn readv_writev_preserve_record_lock() -> Result<()> {
        if let Some(path) = std::env::var_os(CHILD) {
            let file = File::open(path)?;
            assert_eq!(
                record_lock(file.as_raw_fd(), libc::F_GETLK)?,
                i64::from(libc::F_WRLCK)
            );
            return Ok(());
        }
        let (vm, _thread) = crate::test::java25_thread().await?;
        let file = tempfile::NamedTempFile::new()?;
        let fd = i64::from(file.as_file().as_raw_fd());
        let (std_file, path) = file.into_parts();
        vm.file_handles()
            .insert(fd, (tokio::fs::File::from_std(std_file), false).into())
            .await?;
        assert_eq!(
            managed_files::lock_range(&*vm, fd, 0, 1, false, false).await?,
            0
        );
        assert_eq!(
            managed_files::writev(&*vm, fd, vec![b"ab".to_vec(), b"cd".to_vec()]).await?,
            4
        );
        managed_files::seek(&*vm, fd, SeekFrom::Start(0)).await?;
        let (n, chunks) = managed_files::readv(&*vm, fd, vec![vec![0; 2], vec![0; 2]]).await?;
        assert_eq!(n, 4);
        assert_eq!(chunks, vec![b"ab".to_vec(), b"cd".to_vec()]);
        run_child(Stdio::null(), Stdio::inherit(), &path.to_string_lossy()).await?;
        managed_files::close(vm.file_handles(), fd).await;
        Ok(())
    }

    #[tokio::test]
    async fn transfer_from_failed_write_preserves_stdin() -> Result<()> {
        check_transfer_progress(false, false, false).await
    }

    #[tokio::test]
    async fn transfer_from_short_write_reports_progress() -> Result<()> {
        check_transfer_progress(true, false, false).await
    }

    #[tokio::test]
    async fn transfer_from_short_append_reports_progress() -> Result<()> {
        check_transfer_progress(true, true, false).await
    }

    #[tokio::test]
    async fn transfer_from_short_write_retains_redirected_suffix() -> Result<()> {
        check_transfer_progress(true, false, true).await
    }

    struct RestoreFsize(libc::rlimit);

    impl Drop for RestoreFsize {
        #[expect(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: `self.0` came from `getrlimit(RLIMIT_FSIZE)` and `rlim_max` was unchanged.
            unsafe {
                let _ = libc::setrlimit(libc::RLIMIT_FSIZE, &raw const self.0);
            }
        }
    }

    #[expect(unsafe_code)]
    async fn check_transfer_progress(partial: bool, append: bool, redirected: bool) -> Result<()> {
        if std::env::var_os(CHILD).is_none() {
            let mut file = tempfile::tempfile()?;
            file.write_all(b"abcd")?;
            file.rewind()?;
            return run_child(file, Stdio::null(), "short").await;
        }
        let (vm, thread) = if redirected {
            let (vm, thread, _) = crate::test::version_thread_with_stdio(
                ristretto_classloader::JAVA_25_VERSION,
                b"abcd".to_vec(),
            )
            .await?;
            (vm, thread)
        } else {
            crate::test::java25_thread().await?
        };
        let output = tempfile::NamedTempFile::new()?;
        let dst = vm.next_nio_fd();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .append(append)
            .open(output.path())?;
        vm.file_handles()
            .insert(
                i64::from(dst),
                (tokio::fs::File::from_std(file), append).into(),
            )
            .await?;
        let params = Parameters::new(vec![
            make_stdio_fd(&thread, 0).await?,
            make_stdio_fd(&thread, dst).await?,
            Value::Long(0),
            Value::Long(4),
            Value::from(append),
        ]);
        let limit = if partial { 2 } else { 0 };
        let mut previous = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: this isolated child lowers only its soft RLIMIT_FSIZE while
        // suppressing SIGXFSZ so that a short write is followed by EFBIG, then
        // restores the previous limit before exiting so coverage runtimes can
        // write profile files cleanly.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &raw mut previous), 0);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        }
        let limits = libc::rlimit {
            rlim_cur: limit,
            rlim_max: previous.rlim_max,
        };
        // SAFETY: lowering only the soft limit is reversible by `RestoreFsize`.
        unsafe {
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &raw const limits), 0);
        }
        let restore = RestoreFsize(previous);
        let result = transfer_from0(thread, params).await;
        drop(restore);
        if partial {
            assert_eq!(result?, Some(Value::Long(2)));
            assert_eq!(std::fs::read(output.path())?, b"ab");
        } else {
            crate::test::assert_stdio_io_exception("transferFrom", result);
            assert_eq!(std::fs::metadata(output.path())?.len(), 0);
        }
        if redirected {
            let mut remaining = [0; 2];
            assert_eq!(managed_files::read(&*vm, 0, &mut remaining).await?, 2);
            assert_eq!(&remaining, b"cd");
        } else {
            let pos = managed_files::seek(&*vm, 0, SeekFrom::Current(0)).await?;
            assert_eq!(pos, if partial { 2 } else { 0 });
        }
        Ok(())
    }

    #[tokio::test]
    async fn host_stdio_queries_locks_clones_and_transfers() -> Result<()> {
        match std::env::var(CHILD).as_deref() {
            Ok("host-regular") => {
                let (vm, _thread) = crate::test::java25_thread().await?;
                assert!(!managed_files::is_other(&*vm, 0).await?);
                assert_eq!(managed_files::available(&*vm, 0).await?, 4);
                let (n, chunks) =
                    managed_files::readv(&*vm, 0, vec![vec![0; 2], vec![0; 2]]).await?;
                assert_eq!(n, 4);
                assert_eq!(chunks.first().map(Vec::as_slice), Some(&b"ab"[..]));
                assert_eq!(chunks.get(1).map(Vec::as_slice), Some(&b"cd"[..]));
                assert_eq!(managed_files::lock(&*vm, 0, true, true).await?, 0);
                managed_files::unlock(&*vm, 0).await?;
                let _cloned = managed_files::try_clone(&*vm, 1).await?;
                managed_files::sync_all(&*vm, 1).await?;
                managed_files::sync_data(&*vm, 1).await?;

                let mut src = tempfile::NamedTempFile::new()?;
                src.write_all(b"WXYZ")?;
                src.flush()?;
                let src_file = tokio::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(src.path())
                    .await?;
                let src_fd = i64::from(vm.next_nio_fd());
                vm.file_handles()
                    .insert(src_fd, (src_file, false).into())
                    .await?;
                assert_eq!(
                    managed_files::transfer_regular(&*vm, src_fd, 1, vec![0; 4], Some(0)).await?,
                    4
                );
                managed_files::close(vm.file_handles(), src_fd).await;
                Ok(())
            }
            Ok("host-pipe") => {
                let (vm, _thread) = crate::test::java25_thread().await?;
                assert!(managed_files::is_other(&*vm, 0).await?);
                assert_eq!(managed_files::available(&*vm, 0).await?, 2);
                assert!(managed_files::write_at(&*vm, 1, b"a", 0).await.is_err());
                assert!(managed_files::sync_all(&*vm, 1).await.is_err());
                Ok(())
            }
            _ => {
                let mut input = tempfile::tempfile()?;
                input.write_all(b"abcd")?;
                input.rewind()?;
                let output = tempfile::NamedTempFile::new()?;
                let output_writer = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(output.path())?;
                run_child(input, output_writer, "host-regular").await?;
                assert!(std::fs::read(output.path())?.starts_with(b"WXYZ"));

                let (reader, mut writer) = std::io::pipe()?;
                writer.write_all(b"hi")?;
                let (_out_reader, out_writer) = std::io::pipe()?;
                run_child(
                    std::os::fd::OwnedFd::from(reader),
                    std::os::fd::OwnedFd::from(out_writer),
                    "host-pipe",
                )
                .await
            }
        }
    }

    #[tokio::test]
    #[expect(unsafe_code)]
    async fn register_descriptor_moves_stdio_range() -> Result<()> {
        use crate::sun::nio::ch::posix::{close_descriptor, register_descriptor};
        use std::os::fd::IntoRawFd;

        if std::env::var_os(CHILD).is_none() {
            return run_child(Stdio::null(), Stdio::inherit(), "posix-reg").await;
        }
        let (vm, _thread) = crate::test::java25_thread().await?;
        let saved = std::io::stdout().as_fd().try_clone_to_owned()?;
        // SAFETY: isolated child owns stdout and restores it before returning.
        assert_eq!(unsafe { libc::close(1) }, 0);
        let dev_null = File::open("/dev/null")?.into_raw_fd();
        assert_eq!(dev_null, 1);
        let moved = register_descriptor(&*vm, dev_null)?;
        // SAFETY: saved remains live for the entire dup2 call.
        assert_eq!(unsafe { libc::dup2(saved.as_raw_fd(), 1) }, 1);
        assert!(moved > 2, "expected fd > 2, got {moved}");
        assert!(close_descriptor(&*vm, moved)?);

        let normal = File::open("/dev/null")?.into_raw_fd();
        assert!(normal > 2);
        let kept = register_descriptor(&*vm, normal)?;
        assert_eq!(kept, normal);
        assert!(close_descriptor(&*vm, kept)?);
        Ok(())
    }
}

#[tokio::test]
async fn interrupted_custom_read_preserves_late_data() -> Result<()> {
    use std::io::Read;
    use std::sync::mpsc;
    struct Reader(parking_lot::Mutex<mpsc::Receiver<u8>>);
    impl Read for Reader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let value = self.0.get_mut().recv().map_err(std::io::Error::other)?;
            if let Some(byte) = buf.first_mut() {
                *byte = value;
                Ok(1)
            } else {
                Ok(0)
            }
        }
    }
    let (send, recv) = mpsc::channel();
    let input = Arc::new(tokio::sync::Mutex::new(Reader(parking_lot::Mutex::new(
        recv,
    ))));
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdin(input.clone())
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
    let fd = tests::make_stdio_fd(&thread, 0).await?;
    let address = vm.native_memory().allocate(1).expect("one byte");
    let read = read_0(
        thread.clone(),
        Parameters::new(vec![fd, Value::Long(address), Value::Int(1)]),
    );
    let (result, signal) = tokio::join!(
        timeout(Duration::from_secs(2), read),
        signal_after_start(thread)
    );
    signal?;
    send.send(b'X').expect("late byte");
    send.send(b'Y').expect("next byte");
    drop(send);
    assert_eq!(
        result.expect("custom read ignored close")?,
        Some(Value::Int(-3))
    );
    let mut next = [0];
    for byte in b"XY" {
        assert_eq!(managed_files::read(&*vm, 0, &mut next).await?, 1);
        assert_eq!(next, [*byte]);
    }
    Ok(())
}

#[tokio::test]
async fn delayed_writer_reports_actual_progress() -> Result<()> {
    struct Delayed {
        gate: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
        bytes: Vec<u8>,
    }
    impl Write for Delayed {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.gate.get_mut().recv().map_err(std::io::Error::other)?;
            self.bytes.extend(buf.iter().take(1));
            Ok(buf.len().min(1))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (release, gate) = std::sync::mpsc::channel();
    let output = Arc::new(tokio::sync::Mutex::new(Delayed {
        gate: parking_lot::Mutex::new(gate),
        bytes: vec![],
    }));
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdout(output.clone())
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
    let fd = tests::make_stdio_fd(&thread, 1).await?;
    let address = vm.native_memory().allocate(2).expect("bytes");
    vm.native_memory().write_bytes(address, b"XY");
    let args = Parameters::new(vec![fd, Value::Long(address), Value::Int(2)]);
    #[cfg(windows)]
    let write = {
        let mut args = args;
        args.push(Value::Int(0));
        write0(thread.clone(), args)
    };
    #[cfg(unix)]
    let write = write_0(thread.clone(), args);
    let interrupt = async {
        signal_after_start(thread).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        release.send(()).expect("release writer");
        Ok::<_, ristretto_types::Error>(())
    };
    let (written, signal) = tokio::join!(timeout(Duration::from_secs(3), write), interrupt);
    signal?;
    assert_eq!(output.lock().await.bytes, b"X");
    assert_eq!(
        written.expect("write did not complete")?,
        Some(Value::Int(1))
    );
    Ok(())
}

#[tokio::test]
async fn uncooperative_writer_close_keeps_buffered_bytes() -> Result<()> {
    struct Stalled {
        gate: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
        started: Option<tokio::sync::oneshot::Sender<()>>,
        bytes: Vec<u8>,
    }
    impl Write for Stalled {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Some(started) = self.started.take() {
                let _ = started.send(());
                self.gate.get_mut().recv().map_err(std::io::Error::other)?;
            }
            self.bytes.extend(buf.iter().take(1));
            Ok(buf.len().min(1))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (release, gate) = std::sync::mpsc::channel();
    let (started, running) = tokio::sync::oneshot::channel();
    let output = Arc::new(tokio::sync::Mutex::new(Stalled {
        gate: parking_lot::Mutex::new(gate),
        started: Some(started),
        bytes: vec![],
    }));
    let config = ristretto_vm::ConfigurationBuilder::new()
        .stdout(output.clone())
        .batch_compilation(false)
        .build()?;
    let vm = ristretto_vm::VM::new(config).await?;
    let thread = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 3);
    let fd = tests::make_stdio_fd(&thread, 1).await?;
    let address = vm.native_memory().allocate(2).expect("bytes");
    vm.native_memory().write_bytes(address, b"XY");
    let args = Parameters::new(vec![fd, Value::Long(address), Value::Int(2)]);
    #[cfg(windows)]
    let write = {
        let mut args = args;
        args.push(Value::Int(0));
        write0(thread.clone(), args)
    };
    #[cfg(unix)]
    let write = write_0(thread.clone(), args);
    let interrupt = async {
        timeout(Duration::from_secs(2), running)
            .await
            .expect("start")
            .expect("writer");
        signal_after_start(thread).await
    };
    let (written, signal) = tokio::join!(timeout(Duration::from_secs(3), write), interrupt);
    signal?;
    // Only release the opaque writer once the Java operation has returned.
    release.send(()).expect("release writer");
    assert_eq!(
        written.expect("close waited for the writer")?,
        Some(Value::Int(2))
    );
    let delivered = timeout(Duration::from_secs(2), output.lock())
        .await
        .expect("late write");
    assert_eq!(delivered.bytes, b"XY");
    Ok(())
}
