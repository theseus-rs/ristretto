#![expect(
    clippy::expect_used,
    clippy::panic_in_result_fn,
    reason = "integration tests assert VM stdio behavior"
)]

use ristretto_classloader::{JAVA_17_VERSION, JAVA_25_VERSION, Reference, Value};
use ristretto_vm::{ConfigurationBuilder, Error, Result, VM};
use std::io::Cursor;
use std::sync::Arc;
use tokio::sync::Mutex;

async fn invoke_expect_io_exception(
    vm: &VM,
    class_name: &str,
    method: &str,
    args: &[Value],
    label: &str,
) -> Result<()> {
    let err = vm.invoke(class_name, method, args).await.expect_err(label);
    check_io_exception(vm, err, label).await
}

async fn check_io_exception(vm: &VM, err: Error, label: &str) -> Result<()> {
    let (class, message) = match err {
        Error::Throwable(thrown) => {
            let object = thrown.as_object_ref()?;
            let message = object
                .value("detailMessage")
                .ok()
                .and_then(|v| v.as_string().ok())
                .unwrap_or_default();
            (object.class().clone(), message)
        }
        // Invoking a native method directly can return its JavaError before
        // the interpreter has constructed the throwable (e.g. Java 17 sync).
        Error::JavaError(error) => (vm.class(error.class_name()).await?, error.message()),
        other => {
            return Err(Error::InternalError(format!(
                "{label} expected IOException, got {other:?}"
            )));
        }
    };
    let io_exception = vm.class("java.io.IOException").await?;
    if !Arc::ptr_eq(&class, &io_exception) && !class.is_subclass_of(&io_exception)? {
        return Err(Error::InternalError(format!(
            "{label} expected IOException, got {}: {message}",
            class.name()
        )));
    }
    assert!(
        !message.contains("File handle not found") && !message.contains("bad fd"),
        "{label} reported missing file descriptor: {message}"
    );
    Ok(())
}

#[tokio::test]
async fn test_stdio_rejects_linkage_errors() -> Result<()> {
    let vm = VM::new(
        ConfigurationBuilder::new()
            .batch_compilation(false)
            .build()?,
    )
    .await?;
    let error = vm
        .object("java.lang.UnsatisfiedLinkError", "", &[] as &[Value])
        .await?;
    let result = check_io_exception(&vm, Error::Throwable(error), "missing intrinsic").await;
    assert!(
        matches!(result, Err(Error::InternalError(msg)) if msg.contains("UnsatisfiedLinkError"))
    );
    Ok(())
}

async fn verify_stdin_channel(vm: &VM, fis: &Value, expect_skip_supported: bool) -> Result<()> {
    let in_channel = vm
        .invoke(
            "java.io.FileInputStream",
            "getChannel()Ljava/nio/channels/FileChannel;",
            std::slice::from_ref(fis),
        )
        .await?
        .expect("in channel");

    #[cfg(not(target_os = "windows"))]
    let size_result = vm
        .invoke(
            "java.nio.channels.FileChannel",
            "size()J",
            std::slice::from_ref(&in_channel),
        )
        .await;
    #[cfg(not(target_os = "windows"))]
    assert_eq!(size_result?.expect("size").as_i64()?, 0);
    #[cfg(target_os = "windows")]
    invoke_expect_io_exception(
        vm,
        "java.nio.channels.FileChannel",
        "size()J",
        std::slice::from_ref(&in_channel),
        "inChannel.size()",
    )
    .await?;

    let buf_arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i8; 4]));
    let byte_buf = vm
        .invoke(
            "java.nio.ByteBuffer",
            "wrap([B)Ljava/nio/ByteBuffer;",
            std::slice::from_ref(&buf_arr),
        )
        .await?
        .expect("byte buffer");
    let read_n = vm
        .invoke(
            "java.nio.channels.FileChannel",
            "read(Ljava/nio/ByteBuffer;)I",
            &[in_channel.clone(), byte_buf],
        )
        .await?
        .expect("read count")
        .as_i32()?;
    assert_eq!(read_n, 4);
    let read_bytes: Vec<u8> = buf_arr
        .as_byte_vec_ref()?
        .iter()
        .map(|b| b.cast_unsigned())
        .collect();
    if expect_skip_supported {
        assert_eq!(&read_bytes, b"6789");
    } else {
        assert_eq!(&read_bytes, b"0123");
    }

    invoke_expect_io_exception(
        vm,
        "java.nio.channels.FileChannel",
        "position()J",
        std::slice::from_ref(&in_channel),
        "inChannel.position()",
    )
    .await?;

    let pread_buf = vm
        .invoke(
            "java.nio.ByteBuffer",
            "allocate(I)Ljava/nio/ByteBuffer;",
            &[Value::Int(4)],
        )
        .await?
        .expect("pread buffer");
    invoke_expect_io_exception(
        vm,
        "java.nio.channels.FileChannel",
        "read(Ljava/nio/ByteBuffer;J)I",
        &[in_channel, pread_buf, Value::Long(0)],
        "inChannel.read(buf, 0)",
    )
    .await
}

async fn wrap_bytes(vm: &VM, bytes: &[u8]) -> Result<Value> {
    let signed: Vec<i8> = bytes.iter().map(|b| b.cast_signed()).collect();
    let arr = Value::new_object(vm.garbage_collector(), Reference::from(signed));
    Ok(vm
        .invoke(
            "java.nio.ByteBuffer",
            "wrap([B)Ljava/nio/ByteBuffer;",
            &[arr],
        )
        .await?
        .expect("byte buffer"))
}

async fn open_output_channel(vm: &VM, fd: &Value) -> Result<Value> {
    let fos = vm
        .object(
            "java.io.FileOutputStream",
            "Ljava/io/FileDescriptor;",
            std::slice::from_ref(fd),
        )
        .await?;
    Ok(vm
        .invoke(
            "java.io.FileOutputStream",
            "getChannel()Ljava/nio/channels/FileChannel;",
            std::slice::from_ref(&fos),
        )
        .await?
        .expect("output channel"))
}

async fn verify_output_channels(vm: &VM, fd_out: &Value, fd_err: &Value) -> Result<()> {
    let out_channel = open_output_channel(vm, fd_out).await?;
    let out_buf = wrap_bytes(vm, b"stdout-ok").await?;
    let written = vm
        .invoke(
            "java.nio.channels.FileChannel",
            "write(Ljava/nio/ByteBuffer;)I",
            &[out_channel.clone(), out_buf],
        )
        .await?
        .expect("written count")
        .as_i32()?;
    assert_eq!(written, 9);

    for metadata in [true, false] {
        vm.invoke(
            "java.nio.channels.FileChannel",
            "force(Z)V",
            &[out_channel.clone(), Value::from(metadata)],
        )
        .await?;
    }

    let pwrite_buf = wrap_bytes(vm, b"x").await?;
    invoke_expect_io_exception(
        vm,
        "java.nio.channels.FileChannel",
        "write(Ljava/nio/ByteBuffer;J)I",
        &[out_channel.clone(), pwrite_buf, Value::Long(0)],
        "outChannel.write(buf, 0)",
    )
    .await?;

    invoke_expect_io_exception(
        vm,
        "java.nio.channels.FileChannel",
        "truncate(J)Ljava/nio/channels/FileChannel;",
        &[out_channel.clone(), Value::Long(0)],
        "outChannel.truncate(0)",
    )
    .await?;

    invoke_expect_io_exception(
        vm,
        "java.nio.channels.FileChannel",
        "tryLock()Ljava/nio/channels/FileLock;",
        std::slice::from_ref(&out_channel),
        "outChannel.tryLock()",
    )
    .await?;

    let err_channel = open_output_channel(vm, fd_err).await?;
    let err_buf = wrap_bytes(vm, b"stderr-ok").await?;
    let err_written = vm
        .invoke(
            "java.nio.channels.FileChannel",
            "write(Ljava/nio/ByteBuffer;)I",
            &[err_channel, err_buf],
        )
        .await?
        .expect("err written")
        .as_i32()?;
    assert_eq!(err_written, 9);
    Ok(())
}

async fn run_stdio_regression(java_version: &str, expect_skip_supported: bool) -> Result<()> {
    let stdin_data = b"0123456789abcdefghij".to_vec();
    let stdin = Arc::new(Mutex::new(Cursor::new(stdin_data)));
    let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));

    let configuration = ConfigurationBuilder::new()
        .java_version(java_version)
        .stdin(stdin)
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .batch_compilation(false)
        .build()?;
    let vm = VM::new(configuration).await?;

    let fd_class = vm.class("java.io.FileDescriptor").await?;
    let fd_in = fd_class.static_value("in")?;
    let fd_out = fd_class.static_value("out")?;
    let fd_err = fd_class.static_value("err")?;

    // SyncFailedException is a subclass of IOException.
    let invalid_fd = vm
        .object("java.io.FileDescriptor", "", &[] as &[Value])
        .await?;
    invoke_expect_io_exception(
        &vm,
        "java.io.FileDescriptor",
        "sync()V",
        &[invalid_fd],
        "invalid descriptor sync()",
    )
    .await?;

    for fd in [&fd_in, &fd_out, &fd_err] {
        vm.invoke(
            "java.io.FileDescriptor",
            "sync()V",
            std::slice::from_ref(fd),
        )
        .await?;
    }

    let fis = vm
        .object(
            "java.io.FileInputStream",
            "Ljava/io/FileDescriptor;",
            std::slice::from_ref(&fd_in),
        )
        .await?;
    let available = vm
        .invoke(
            "java.io.FileInputStream",
            "available()I",
            std::slice::from_ref(&fis),
        )
        .await?
        .expect("available result")
        .as_i32()?;
    assert_eq!(available, 0);

    if expect_skip_supported {
        let skipped = vm
            .invoke(
                "java.io.FileInputStream",
                "skip(J)J",
                &[fis.clone(), Value::Long(5)],
            )
            .await?
            .expect("skip result")
            .as_i64()?;
        assert_eq!(skipped, 5);
        let next_byte = vm
            .invoke(
                "java.io.FileInputStream",
                "read()I",
                std::slice::from_ref(&fis),
            )
            .await?
            .expect("read byte")
            .as_i32()?;
        assert_eq!(next_byte, i32::from(b'5'));
    } else {
        invoke_expect_io_exception(
            &vm,
            "java.io.FileInputStream",
            "skip(J)J",
            &[fis.clone(), Value::Long(5)],
            "FileInputStream.skip on JDK 17 redirected stdin",
        )
        .await?;
    }

    verify_stdin_channel(&vm, &fis, expect_skip_supported).await?;
    verify_output_channels(&vm, &fd_out, &fd_err).await?;

    assert_eq!(*stdout.lock().await, b"stdout-ok");
    assert_eq!(*stderr.lock().await, b"stderr-ok");
    Ok(())
}

#[tokio::test]
async fn test_stdio_file_descriptor_java17() -> Result<()> {
    run_stdio_regression(JAVA_17_VERSION, false).await
}

#[tokio::test]
async fn test_stdio_file_descriptor_java25() -> Result<()> {
    run_stdio_regression(JAVA_25_VERSION, true).await
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_stdio_pipe_close_and_interrupt() -> Result<()> {
    check_pipe_close(false).await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_stdio_virtual_thread_close() -> Result<()> {
    check_pipe_close(true).await
}

#[cfg(not(target_family = "wasm"))]
async fn check_pipe_close(virtual_thread: bool) -> Result<()> {
    use ristretto_vm::ClassPath;
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::process::Command;
    use tokio::time::timeout;

    const FIXTURE: &str = "RISTRETTO_STDIN_PIPE_FIXTURE";
    if let Some(classes) = std::env::var_os(FIXTURE) {
        let cases = if virtual_thread {
            &[(
                JAVA_25_VERSION,
                false,
                "java.nio.channels.AsynchronousCloseException",
            )][..]
        } else {
            &[
                (
                    JAVA_17_VERSION,
                    false,
                    "java.nio.channels.AsynchronousCloseException",
                ),
                (
                    ristretto_classloader::JAVA_21_VERSION,
                    false,
                    "java.nio.channels.AsynchronousCloseException",
                ),
                (
                    JAVA_25_VERSION,
                    true,
                    "java.nio.channels.ClosedByInterruptException",
                ),
            ][..]
        };
        for &(version, interrupt, expected) in cases {
            let config = ConfigurationBuilder::new()
                .class_path(ClassPath::from(&[PathBuf::from(&classes)]))
                .java_version(version)
                .batch_compilation(false)
                .build()?;
            let stdin = config.stdin();
            let vm = VM::new(config).await?;
            if virtual_thread {
                vm.invoke("Test", "startVirtual()V", &[] as &[Value])
                    .await?;
            } else {
                vm.invoke("Test", "start(Z)V", &[interrupt]).await?;
            }
            // Wait for the reader to own stdin before closing the channel.
            while stdin.try_lock().is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let result = vm
                .try_invoke("Test", "finish(Z)Ljava/lang/String;", &[interrupt])
                .await?;
            assert_eq!(result.as_string()?, expected);
        }
        return Ok(());
    }

    // Give only the subprocess an empty, open stdin pipe. A blocked native
    // read must not prevent either the Java thread or the runtime from exiting.
    let classes = compile_pipe_fixture().await?;
    let (reader, _writer) = std::io::pipe()?;
    let test = std::thread::current().name().expect("test name").to_owned();
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", &test])
        .env(FIXTURE, classes.path())
        .stdin(reader)
        .kill_on_drop(true)
        .spawn()?;
    let status = timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("closing stdin blocked until input arrived")?;
    assert!(status.success());
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn compile_pipe_fixture() -> Result<tempfile::TempDir> {
    use std::path::Path;
    use tokio::process::Command;
    let classes = tempfile::tempdir()?;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stdio_pipe/Test.java");
    let (home, _, _) =
        ristretto_classloader::runtime::version_class_loader(JAVA_17_VERSION).await?;
    let status = Command::new(home.join("bin/javac"))
        .arg("-d")
        .arg(classes.path())
        .arg(source)
        .status()
        .await?;
    assert!(status.success());
    Ok(classes)
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_stdio_pending_lock_close() -> Result<()> {
    use ristretto_vm::ClassPath;
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::process::Command;

    const CHILD: &str = "RISTRETTO_PENDING_LOCK_CHILD";
    let Some(classes) = std::env::var_os(CHILD) else {
        let file = tempfile::NamedTempFile::new()?;
        file.as_file().lock()?;
        let compiled;
        let classes = if let Some(path) = std::env::var_os("RISTRETTO_STDIN_PIPE_FIXTURE") {
            PathBuf::from(path)
        } else {
            compiled = compile_pipe_fixture().await?;
            compiled.path().to_path_buf()
        };
        let name = std::thread::current().name().expect("test name").to_owned();
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", &name, "--nocapture"])
            .env(CHILD, classes)
            .stdin(file.reopen()?)
            .kill_on_drop(true)
            .spawn()?;
        let status = tokio::time::timeout(Duration::from_secs(25), child.wait())
            .await
            .expect("close stranded a pending lock")?;
        assert!(status.success());
        return Ok(());
    };
    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[PathBuf::from(classes)]))
        .java_version(JAVA_25_VERSION)
        .batch_compilation(false)
        .build()?;
    let vm = VM::new(config).await?;
    vm.invoke("Test", "startLock()V", &[] as &[Value]).await?;
    while vm
        .try_invoke("Test", "enteringLock()Z", &[] as &[Value])
        .await?
        .as_i32()?
        == 0
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Wait until Java has registered the pending lock on the channel.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let result = vm
        .try_invoke("Test", "finish(Z)Ljava/lang/String;", &[false])
        .await?;
    assert_eq!(
        result.as_string()?,
        "java.nio.channels.AsynchronousCloseException"
    );
    Ok(())
}

#[cfg(unix)]
mod transfers {
    use super::*;
    use ristretto_classloader::JAVA_21_VERSION;
    use ristretto_vm::ClassPath;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, AsRawFd};
    use std::path::{Path, PathBuf};
    use std::time::Duration;
    use tokio::process::Command;

    const CLASSES: &str = "RISTRETTO_TRANSFER_FIXTURE";

    #[expect(unsafe_code)]
    fn set_nonblocking(file: &File, value: bool) -> std::io::Result<()> {
        // SAFETY: the test owns this pipe, and both commands take integer arguments.
        unsafe {
            let fd = file.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            let flags = if value {
                flags | libc::O_NONBLOCK
            } else {
                flags & !libc::O_NONBLOCK
            };
            if libc::fcntl(fd, libc::F_SETFL, flags) < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    async fn check(version: &str, close: bool) -> Result<()> {
        let Some(classes) = std::env::var_os(CLASSES) else {
            let dir = tempfile::tempdir()?;
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/stdio_transfer/Test.java");
            let (home, _, _) =
                ristretto_classloader::runtime::version_class_loader(JAVA_17_VERSION).await?;
            let status = Command::new(home.join("bin/javac"))
                .arg("-d")
                .arg(dir.path())
                .arg(fixture)
                .status()
                .await?;
            assert!(status.success());
            let (reader, writer) = std::io::pipe()?;
            let name = std::thread::current().name().expect("test name").to_owned();
            let mut child = Command::new(std::env::current_exe()?)
                .args(["--exact", &name, "--nocapture"])
                .stdin(reader)
                .stdout(writer)
                .env(CLASSES, dir.path())
                .kill_on_drop(true)
                .spawn()?;
            let result = tokio::time::timeout(Duration::from_secs(25), child.wait())
                .await
                .expect("transfer stalled with full output pipe")?;
            assert!(result.success());
            return Ok(());
        };
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[PathBuf::from(classes)]))
            .java_version(version)
            .batch_compilation(false)
            .build()?;
        let output = config.stdout();
        let vm = VM::new(config).await?;
        let src = tempfile::NamedTempFile::new()?;
        src.as_file().set_len(16384)?;
        let path = src.path().to_string_lossy().into_owned();
        let mut pipe = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
        set_nonblocking(&pipe, true)?;
        for chunk in [&[0; 4096][..], &[0][..]] {
            loop {
                match pipe.write(chunk) {
                    Ok(n) => assert_ne!(n, 0),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) => return Err(err.into()),
                }
            }
        }
        if close {
            set_nonblocking(&pipe, false)?;
            vm.invoke("Test", "start(Ljava/lang/String;)V", &[path])
                .await?;
            while output.try_lock().is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let result = vm
                .try_invoke("Test", "finish()Ljava/lang/String;", &[] as &[Value])
                .await?;
            assert_eq!(
                result.as_string()?,
                "java.nio.channels.AsynchronousCloseException"
            );
        } else {
            let target = tempfile::NamedTempFile::new()?;
            let target = target.path().to_string_lossy().into_owned();
            let result = vm
                .try_invoke(
                    "Test",
                    "afterFileTransfer(Ljava/lang/String;Ljava/lang/String;)J",
                    &[path, target],
                )
                .await?;
            assert_eq!(result, Value::Long(0));
        }
        let mut input = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
        set_nonblocking(&input, true)?;
        while let Ok(n) = input.read(&mut [0; 8192]) {
            assert_ne!(n, 0);
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_destination_java17() -> Result<()> {
        check(JAVA_17_VERSION, true).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn close_destination_java21() -> Result<()> {
        check(JAVA_21_VERSION, true).await
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nonblocking_after_file_java21() -> Result<()> {
        check(JAVA_21_VERSION, false).await
    }
}
