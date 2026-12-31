//! Standard stream (`stdin` / `stdout` / `stderr`) fallback operations for managed file descriptors.
//!
//! Standard descriptors `0`, `1`, and `2` are not mounted in `VM::file_handles()`. When an
//! intrinsic targets one of these descriptors and it is absent from `file_handles`, these helpers
//! either route I/O through the VM's configured `stdin`/`stdout`/`stderr` streams (when redirected
//! or on WebAssembly) or borrow the host standard descriptor without ever closing it.

use ristretto_types::VM;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::handles::{FileHandle, FileModeFlags};
use std::io::{SeekFrom, Write};
#[cfg(not(target_family = "wasm"))]
use std::mem::ManuallyDrop;

/// Identifies one of the three standard I/O file descriptors (`0`, `1`, `2`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StdioStream {
    /// Standard input (`fd == 0`).
    Stdin,
    /// Standard output (`fd == 1`).
    Stdout,
    /// Standard error (`fd == 2`).
    Stderr,
}

impl StdioStream {
    /// Maps a numeric Java file descriptor to a [`StdioStream`], if it is `0`, `1`, or `2`.
    #[must_use]
    pub(crate) const fn from_fd(fd: i64) -> Option<Self> {
        match fd {
            0 => Some(Self::Stdin),
            1 => Some(Self::Stdout),
            2 => Some(Self::Stderr),
            _ => None,
        }
    }

    /// Returns `true` if this standard stream was redirected away from the host OS descriptor.
    pub(crate) fn is_redirected<V: VM + ?Sized>(self, vm: &V) -> bool {
        match self {
            Self::Stdin => vm.is_stdin_redirected(),
            Self::Stdout => vm.is_stdout_redirected(),
            Self::Stderr => vm.is_stderr_redirected(),
        }
    }

    #[cfg(target_family = "unix")]
    pub(crate) const fn raw_fd(self) -> std::os::fd::RawFd {
        match self {
            Self::Stdin => 0,
            Self::Stdout => 1,
            Self::Stderr => 2,
        }
    }

    #[cfg(target_os = "windows")]
    #[expect(
        unsafe_code,
        reason = "Win32 GetStdHandle lookup for non-redirected host stdio"
    )]
    pub(crate) fn host_handle(self) -> std::io::Result<windows_sys::Win32::Foundation::HANDLE> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };

        let std_id = match self {
            Self::Stdin => STD_INPUT_HANDLE,
            Self::Stdout => STD_OUTPUT_HANDLE,
            Self::Stderr => STD_ERROR_HANDLE,
        };
        // SAFETY: `GetStdHandle` is safe to query with standard handle IDs.
        let handle = unsafe { GetStdHandle(std_id) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::from_raw_os_error(6));
        }
        Ok(handle)
    }

    #[cfg(target_family = "unix")]
    #[expect(unsafe_code, reason = "borrows host stdio fd without taking ownership")]
    pub(super) fn with_borrowed_host_file<R>(self, f: impl FnOnce(&mut std::fs::File) -> R) -> R {
        use std::os::fd::FromRawFd;

        // SAFETY: host process standard descriptors 0, 1, and 2 are open for the lifetime of the
        // process, and `ManuallyDrop` guarantees we never close them.
        let mut file = ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(self.raw_fd()) });
        f(&mut file)
    }

    #[cfg(target_os = "windows")]
    #[expect(
        unsafe_code,
        reason = "borrows host Win32 std handle without taking ownership"
    )]
    fn with_borrowed_host_file<R>(
        self,
        f: impl FnOnce(&mut std::fs::File) -> std::io::Result<R>,
    ) -> std::io::Result<R> {
        use std::os::windows::io::FromRawHandle;

        let handle = self.host_handle()?;
        // SAFETY: `handle` is a validated host standard handle and `ManuallyDrop` guarantees we
        // never close it.
        let mut file = ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(handle) });
        f(&mut file)
    }
}

pub(crate) fn bad_file_descriptor() -> std::io::Error {
    #[cfg(target_family = "unix")]
    {
        std::io::Error::from_raw_os_error(libc::EBADF)
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_ACCESS_DENIED
        std::io::Error::from_raw_os_error(5)
    }
    #[cfg(target_family = "wasm")]
    {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Bad file descriptor")
    }
}

pub(crate) fn illegal_seek() -> std::io::Error {
    #[cfg(target_family = "unix")]
    {
        std::io::Error::from_raw_os_error(libc::ESPIPE)
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_INVALID_FUNCTION
        std::io::Error::from_raw_os_error(1)
    }
    #[cfg(target_family = "wasm")]
    {
        std::io::Error::new(std::io::ErrorKind::NotSeekable, "Illegal seek")
    }
}

pub(crate) fn invalid_argument() -> std::io::Error {
    #[cfg(target_family = "unix")]
    {
        std::io::Error::from_raw_os_error(libc::EINVAL)
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_INVALID_FUNCTION
        std::io::Error::from_raw_os_error(1)
    }
    #[cfg(target_family = "wasm")]
    {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid argument")
    }
}

pub(crate) fn lock_unsupported() -> std::io::Error {
    #[cfg(target_family = "unix")]
    {
        std::io::Error::from_raw_os_error(libc::EBADF)
    }
    #[cfg(target_os = "windows")]
    {
        // ERROR_INVALID_FUNCTION
        std::io::Error::from_raw_os_error(1)
    }
    #[cfg(target_family = "wasm")]
    {
        std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cannot lock standard stream",
        )
    }
}

#[cfg(unix)]
#[expect(unsafe_code)]
fn status_flags(fd: std::os::fd::RawFd) -> std::io::Result<i32> {
    // SAFETY: F_GETFL takes no pointer argument and only queries this descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(flags)
    }
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn append<V: VM + ?Sized>(vm: &V, stream: StdioStream) -> bool {
    #[cfg(unix)]
    {
        !stream.is_redirected(vm)
            && status_flags(stream.raw_fd()).is_ok_and(|flags| flags & libc::O_APPEND != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = (vm, stream);
        false
    }
}

// Polling a socket indefinitely would override its receive/send timeout.
// Let the socket syscall enforce its own deadline.
#[cfg(unix)]
fn is_pipe(stream: StdioStream) -> bool {
    use std::os::unix::fs::FileTypeExt;
    stream.with_borrowed_host_file(|file| file.metadata().is_ok_and(|m| m.file_type().is_fifo()))
}

#[cfg(unix)]
#[expect(unsafe_code)]
fn socket_timeout(fd: std::os::fd::RawFd, option: libc::c_int) -> Option<std::time::Duration> {
    // SAFETY: timeval is a plain C struct; zero-initialization is valid.
    let mut tv: libc::timeval = unsafe { std::mem::zeroed() };
    let mut len = libc::socklen_t::try_from(size_of::<libc::timeval>()).ok()?;
    // SAFETY: `tv` is valid writable storage of size `len`, and `getsockopt`
    // fails cleanly with `ENOTSOCK` on non-socket descriptors.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw mut tv).cast(),
            &raw mut len,
        )
    };
    if rc != 0 || (tv.tv_sec <= 0 && tv.tv_usec <= 0) {
        return None;
    }
    let secs = u64::try_from(tv.tv_sec).ok()?;
    let micros = u64::try_from(tv.tv_usec).ok()?;
    Some(std::time::Duration::from_secs(secs) + std::time::Duration::from_micros(micros))
}

/// Poll only blocking descriptors. A nonblocking syscall must report its own
/// EAGAIN so the stream and channel callers can apply their different contracts.
#[cfg(unix)]
async fn wait_ready(
    fd: std::os::fd::RawFd,
    events: i16,
    deadline: Option<std::time::Instant>,
) -> std::io::Result<()> {
    if status_flags(fd)? & libc::O_NONBLOCK != 0 {
        return Ok(());
    }
    loop {
        let interval = if let Some(deadline) = deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::from_raw_os_error(libc::EAGAIN));
            }
            i32::try_from(remaining.as_millis())
                .unwrap_or(100)
                .clamp(1, 100)
        } else {
            100
        };
        let ready = tokio::task::spawn_blocking(move || {
            crate::sun::nio::ch::net::poll::poll_once(fd, events, interval)
        })
        .await
        .map_err(std::io::Error::other)?;
        match ready {
            Ok(0) => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

pub(super) async fn output_guard<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
) -> std::io::Result<tokio::sync::OwnedMutexGuard<dyn Write + Send + Sync>> {
    let writer = match stream {
        StdioStream::Stdin => return Err(bad_file_descriptor()),
        StdioStream::Stdout => vm.stdout(),
        StdioStream::Stderr => vm.stderr(),
    };
    Ok(writer.lock_owned().await)
}

#[cfg(not(target_family = "wasm"))]
use crate::sun::nio::ch::interruptible::{WritePhase, blocking};

// A channel must report bytes already accepted even if flushing subsequently
// fails. Surface the failure on the next operation under the same stream lock.
#[derive(Default)]
struct PendingFlush {
    stdout: parking_lot::Mutex<Option<std::io::Error>>,
    stderr: parking_lot::Mutex<Option<std::io::Error>>,
    #[cfg(not(target_family = "wasm"))]
    stdout_worker: crate::sun::nio::ch::interruptible::StreamWorker,
    #[cfg(not(target_family = "wasm"))]
    stderr_worker: crate::sun::nio::ch::interruptible::StreamWorker,
}

/// A standard stream belongs to its embedder. Closing the Java descriptor
/// reports any deferred delivery failure without closing the underlying writer.
pub(crate) fn check_close<V: VM + ?Sized>(vm: &V, fd: i64) -> ristretto_types::Result<()> {
    if let Some(pending) = vm.resource_manager().get::<PendingFlush>() {
        let error = match fd {
            1 => pending.stdout.lock().take(),
            2 => pending.stderr.lock().take(),
            _ => None,
        };
        if let Some(error) = error {
            return Err(ristretto_types::JavaError::IoException(format!("close: {error}")).into());
        }
    }
    Ok(())
}

enum WriterOp {
    Flush,
    Write(Vec<u8>),
    WriteAll(Vec<u8>),
}

#[cfg(not(target_family = "wasm"))]
fn run_writer_op(
    writer: &mut (dyn Write + Send + Sync),
    previous: &parking_lot::Mutex<Option<std::io::Error>>,
    preflush: bool,
    op: WriterOp,
    transition: &mut dyn FnMut(WritePhase) -> std::io::Result<bool>,
) -> std::io::Result<usize> {
    let deferred = previous.lock().take();
    if let Some(error) = deferred {
        return Err(error);
    }
    // BufWriter retries EINTR when write must first empty its existing
    // buffer. Drain that buffer in a cancellable phase before submitting
    // any of this operation's bytes.
    if preflush {
        transition(WritePhase::Flushing(0))?;
        writer.flush()?;
        transition(WritePhase::Resume)?;
    }
    let count = match op {
        WriterOp::Flush => 0,
        WriterOp::WriteAll(data) => {
            writer.write_all(&data)?;
            0
        }
        WriterOp::Write(data) => {
            let total = data.len();
            if total > 0 {
                transition(WritePhase::Writing(total))?;
            }
            let result = writer.write(&data);
            let detached = total > 0 && transition(WritePhase::FinishWrite)?;
            if detached {
                // The channel already returned `total` so close wouldn't hang
                // on an uncooperative writer. Deliver any remaining suffix and
                // record errors for the next operation on this stream.
                let completion = result.and_then(|written| {
                    if written < total
                        && let Some(tail) = data.get(written..)
                    {
                        writer.write_all(tail)?;
                    }
                    writer.flush()
                });
                if let Err(error) = completion {
                    *previous.lock() = Some(error);
                }
                return Ok(total);
            }
            result?
        }
    };
    transition(WritePhase::Flushing(count))?;
    if let Err(error) = writer.flush() {
        if count == 0 {
            return Err(error);
        }
        *previous.lock() = Some(error);
    }
    Ok(count)
}

async fn with_writer<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    preflush: bool,
    op: WriterOp,
) -> std::io::Result<usize> {
    let mut writer = output_guard(vm, stream).await?;
    let pending = vm
        .resource_manager()
        .get_or_init(PendingFlush::default)
        .map_err(std::io::Error::other)?;
    #[cfg(not(target_family = "wasm"))]
    {
        let workers = pending.clone();
        let preflush = preflush && crate::sun::nio::ch::interruptible::in_channel();
        let worker = if stream == StdioStream::Stdout {
            &workers.stdout_worker
        } else {
            &workers.stderr_worker
        };
        worker
            .run(move |transition| {
                let previous = if stream == StdioStream::Stdout {
                    &pending.stdout
                } else {
                    &pending.stderr
                };
                run_writer_op(&mut *writer, previous, preflush, op, transition)
            })
            .await
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = preflush;
        let previous = if stream == StdioStream::Stdout {
            &pending.stdout
        } else {
            &pending.stderr
        };
        let deferred = previous.lock().take();
        if let Some(error) = deferred {
            return Err(error);
        }
        let count = match op {
            WriterOp::Flush => 0,
            WriterOp::WriteAll(data) => {
                writer.write_all(&data)?;
                0
            }
            WriterOp::Write(data) => writer.write(&data)?,
        };
        if let Err(error) = writer.flush() {
            if count == 0 {
                return Err(error);
            }
            *previous.lock() = Some(error);
        }
        Ok(count)
    }
}

async fn flush_writer<V: VM + ?Sized>(vm: &V, stream: StdioStream) -> std::io::Result<()> {
    if stream == StdioStream::Stdin {
        return Ok(());
    }
    with_writer(vm, stream, false, WriterOp::Flush)
        .await
        .map(|_| ())
}

/// Serialize readiness and consumption, so two readers cannot both wake up for
/// the same byte. Dropping a channel read can leave at most a bounded poll on
/// an empty host pipe, never a blocking read that consumes the next byte.
#[cfg(not(target_family = "wasm"))]
async fn with_reader<V: VM + ?Sized, R: Send + 'static>(
    vm: &V,
    operation: impl FnOnce(&mut dyn std::io::Read) -> std::io::Result<R> + Send + 'static,
) -> std::io::Result<R> {
    let stdin = vm.stdin().lock_owned().await;
    #[cfg(unix)]
    if is_pipe(StdioStream::Stdin)
        || (crate::sun::nio::ch::interruptible::needs_poll()
            && !is_regular_file(vm, StdioStream::Stdin))
    {
        let deadline = socket_timeout(libc::STDIN_FILENO, libc::SO_RCVTIMEO)
            .and_then(|timeout| std::time::Instant::now().checked_add(timeout));
        wait_ready(libc::STDIN_FILENO, libc::POLLIN, deadline).await?;
    }
    blocking(move || {
        // Rust's buffered Stdin reads ahead. Borrow the descriptor used by
        // seek/available instead, keeping the guard through the actual read.
        let _guard = stdin;
        StdioStream::Stdin.with_borrowed_host_file(|file| operation(file))
    })
    .await
}

pub(super) async fn read<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    if stream != StdioStream::Stdin {
        return Err(bad_file_descriptor());
    }
    if buf.is_empty() {
        return Ok(0);
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if stream.is_redirected(vm) {
            let input = vm
                .resource_manager()
                .get_or_init(crate::sun::nio::ch::interruptible::InputWorker::default)
                .map_err(std::io::Error::other)?;
            return input.read(vm.stdin(), buf).await;
        }
        let length = buf.len();
        let retry = !crate::sun::nio::ch::interruptible::in_channel();
        let (data, n) = with_reader(vm, move |reader| {
            let mut temp = vec![0u8; length];
            loop {
                match reader.read(&mut temp) {
                    Err(error) if retry && error.kind() == std::io::ErrorKind::Interrupted => {}
                    result => return Ok((temp, result?)),
                }
            }
        })
        .await?;

        let destination = buf
            .get_mut(..n)
            .ok_or_else(|| std::io::Error::other("stdio read destination buffer too small"))?;
        let source = data
            .get(..n)
            .ok_or_else(|| std::io::Error::other("stdio read source buffer too small"))?;
        destination.copy_from_slice(source);
        Ok(n)
    }

    #[cfg(target_family = "wasm")]
    {
        let stdin_lock = vm.stdin();
        let mut stdin = stdin_lock.lock().await;
        loop {
            match stdin.read(buf) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

pub(super) async fn readv<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    mut chunks: Vec<Vec<u8>>,
) -> std::io::Result<(usize, Vec<Vec<u8>>)> {
    if stream != StdioStream::Stdin {
        return Err(bad_file_descriptor());
    }

    let capacity = chunks.iter().try_fold(0usize, |total, chunk| {
        total.checked_add(chunk.len()).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "readv buffer size overflow",
            )
        })
    })?;
    if capacity == 0 {
        return Ok((0, chunks));
    }

    #[cfg(target_family = "unix")]
    if !stream.is_redirected(vm) {
        let retry = !crate::sun::nio::ch::interruptible::in_channel();
        return with_reader(vm, move |reader| {
            let mut buffers = chunks
                .iter_mut()
                .map(|chunk| std::io::IoSliceMut::new(chunk))
                .collect::<Vec<_>>();
            let total = loop {
                match reader.read_vectored(&mut buffers) {
                    Err(error) if retry && error.kind() == std::io::ErrorKind::Interrupted => {}
                    result => break result?,
                }
            };
            Ok((total, chunks))
        })
        .await;
    }

    let mut staging = vec![0u8; capacity];
    let total = read(vm, stream, &mut staging).await?;

    let mut copied = 0;
    for chunk in &mut chunks {
        let remaining = total.saturating_sub(copied);
        let to_copy = remaining.min(chunk.len());
        if to_copy == 0 {
            break;
        }
        let destination = chunk
            .get_mut(..to_copy)
            .ok_or_else(|| std::io::Error::other("stdio readv destination range out of bounds"))?;
        let source = staging
            .get(copied..copied + to_copy)
            .ok_or_else(|| std::io::Error::other("stdio readv source range out of bounds"))?;
        destination.copy_from_slice(source);
        copied += to_copy;
    }

    Ok((total, chunks))
}

pub(super) async fn write<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    buf: &[u8],
) -> std::io::Result<usize> {
    write_bytes(vm, stream, buf.to_vec()).await
}

async fn write_bytes<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    data: Vec<u8>,
) -> std::io::Result<usize> {
    if data.is_empty() && stream != StdioStream::Stdin {
        return Ok(0);
    }
    #[cfg(unix)]
    if !stream.is_redirected(vm) {
        let mut guard = output_guard(vm, stream).await?;
        let regular = is_regular_file(vm, stream);
        // POLLOUT can be false while a short write would succeed. Prefer
        // the syscall when it can be interrupted. Without a wake signal,
        // poll in bounded intervals and submit at most an atomic pipe write.
        let mut data = data;
        if !regular
            && status_flags(stream.raw_fd())? & libc::O_NONBLOCK == 0
            && crate::sun::nio::ch::interruptible::needs_poll()
        {
            if is_pipe(stream) {
                wait_ready(stream.raw_fd(), libc::POLLOUT, None).await?;
                data.truncate(512); // POSIX minimum PIPE_BUF
            } else {
                let deadline = socket_timeout(stream.raw_fd(), libc::SO_SNDTIMEO)
                    .and_then(|timeout| std::time::Instant::now().checked_add(timeout));
                wait_ready(stream.raw_fd(), libc::POLLOUT, deadline).await?;
            }
        }
        return blocking(move || {
            if regular {
                guard.flush()?;
            }
            stream.with_borrowed_host_file(|file| file.write(&data))
        })
        .await;
    }
    with_writer(vm, stream, true, WriterOp::Write(data)).await
}

#[cfg(unix)]
pub(super) fn try_write_all_regular_sync<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    buf: &[u8],
) -> Option<std::io::Result<()>> {
    if stream == StdioStream::Stdin
        || stream.is_redirected(vm)
        || crate::sun::nio::ch::interruptible::in_channel()
    {
        return None;
    }
    let writer_arc = match stream {
        StdioStream::Stdout => vm.stdout(),
        StdioStream::Stderr => vm.stderr(),
        StdioStream::Stdin => return None,
    };
    let mut guard = writer_arc.try_lock().ok()?;
    if let Some(pending) = vm.resource_manager().get::<PendingFlush>() {
        let has_err = match stream {
            StdioStream::Stdout => pending.stdout.lock().is_some(),
            StdioStream::Stderr => pending.stderr.lock().is_some(),
            StdioStream::Stdin => true,
        };
        if has_err {
            return None;
        }
    }
    let raw_fd = stream.raw_fd();
    #[expect(unsafe_code, reason = "fstat check for regular host stdio file")]
    let is_reg = {
        // SAFETY: `libc::stat` is a plain C POD struct valid when zero-initialized.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `raw_fd` is a standard host stdio fd and `&raw mut st` is valid stack storage.
        unsafe {
            libc::fstat(raw_fd, &raw mut st) == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        }
    };
    if !is_reg {
        return None;
    }
    if let Err(err) = guard.flush() {
        return Some(Err(err));
    }
    if buf.is_empty() {
        return Some(Ok(()));
    }
    let mut written = 0usize;
    while written < buf.len() {
        let Some(remaining) = buf.get(written..) else {
            break;
        };
        #[expect(unsafe_code, reason = "direct POSIX write to regular host stdio fd")]
        // SAFETY: `raw_fd` is a live host stdio fd and `remaining` is a valid readable slice.
        let n = unsafe {
            libc::write(
                raw_fd,
                remaining.as_ptr().cast::<libc::c_void>(),
                remaining.len(),
            )
        };
        match n.cmp(&0) {
            std::cmp::Ordering::Greater => {
                #[expect(clippy::cast_sign_loss)]
                {
                    written += n as usize;
                }
            }
            std::cmp::Ordering::Equal => {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                )));
            }
            std::cmp::Ordering::Less => {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Some(Err(err));
            }
        }
    }
    Some(Ok(()))
}

pub(super) async fn write_all<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    buf: &[u8],
) -> std::io::Result<()> {
    if buf.is_empty() && stream != StdioStream::Stdin {
        return Ok(());
    }
    with_writer(vm, stream, false, WriterOp::WriteAll(buf.to_vec()))
        .await
        .map(|_| ())
}

pub(super) async fn writev<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    chunks: Vec<Vec<u8>>,
) -> std::io::Result<usize> {
    write_bytes(vm, stream, chunks.concat()).await
}

pub(super) async fn sync<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    data_only: bool,
) -> std::io::Result<()> {
    // A pipe does not support fsync. Do not queue behind a blocked writer
    // before asking the OS for the descriptor-specific error.
    if cfg!(target_family = "wasm") || stream.is_redirected(vm) || is_regular_file(vm, stream) {
        flush_writer(vm, stream).await?;
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = data_only;
        Ok(())
    }

    #[cfg(target_family = "unix")]
    {
        if stream.is_redirected(vm) {
            return Ok(());
        }
        let raw_fd = stream.raw_fd();
        tokio::task::spawn_blocking(move || {
            #[expect(
                unsafe_code,
                reason = "POSIX fsync/fdatasync on host stdio matches OpenJDK FileDescriptor.sync0"
            )]
            loop {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                // SAFETY: `raw_fd` is a host standard descriptor (0, 1, or 2); `fsync`/`fdatasync`
                // return -1 with errno if the descriptor is closed or does not support syncing.
                let rc = unsafe {
                    if data_only {
                        libc::fdatasync(raw_fd)
                    } else {
                        libc::fsync(raw_fd)
                    }
                };
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                let rc = {
                    let _ = data_only;
                    // SAFETY: `raw_fd` is a host standard descriptor (0, 1, or 2); `fsync`
                    // returns -1 with errno if the descriptor is closed or does not support syncing.
                    unsafe { libc::fsync(raw_fd) }
                };
                if rc == 0 {
                    return Ok(());
                }
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "windows")]
    {
        if stream.is_redirected(vm) {
            return Ok(());
        }
        tokio::task::spawn_blocking(move || {
            stream.with_borrowed_host_file(|file| {
                if data_only {
                    file.sync_data()
                } else {
                    file.sync_all()
                }
            })
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

pub(super) fn metadata<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
) -> std::io::Result<std::fs::Metadata> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, stream);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "metadata unavailable for standard stream",
        ))
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if stream.is_redirected(vm) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "metadata unavailable for redirected standard stream",
            ));
        }
        stream.with_borrowed_host_file(|file| file.metadata())
    }
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "native host stdio size queries are fallible"
    )
)]
pub(super) fn size<V: VM + ?Sized>(vm: &V, stream: StdioStream) -> std::io::Result<u64> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, stream);
        Ok(0)
    }

    #[cfg(target_family = "unix")]
    {
        if stream.is_redirected(vm) {
            return Ok(0);
        }
        stream.with_borrowed_host_file(|file| file.metadata().map(|meta| meta.len()))
    }

    #[cfg(target_os = "windows")]
    {
        if stream.is_redirected(vm) {
            return Err(illegal_seek());
        }
        windows_host_size(stream)
    }
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Win32 GetFileSizeEx on non-redirected host std handle"
)]
fn windows_host_size(stream: StdioStream) -> std::io::Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetFileSizeEx;

    let handle = stream.host_handle()?;
    let mut file_size = 0i64;
    // SAFETY: `handle` is a validated host standard handle and `file_size` is writable storage.
    let ok = unsafe { GetFileSizeEx(handle, &raw mut file_size) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    u64::try_from(file_size).map_err(|_| std::io::Error::other("negative file size"))
}

pub(super) fn is_regular_file<V: VM + ?Sized>(vm: &V, stream: StdioStream) -> bool {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, stream);
        false
    }

    #[cfg(target_family = "unix")]
    {
        if stream.is_redirected(vm) {
            return false;
        }
        stream.with_borrowed_host_file(|file| file.metadata().is_ok_and(|meta| meta.is_file()))
    }

    #[cfg(target_os = "windows")]
    {
        if stream.is_redirected(vm) {
            return false;
        }
        windows_host_file_type(stream) == windows_sys::Win32::Storage::FileSystem::FILE_TYPE_DISK
            && stream
                .with_borrowed_host_file(|file| file.metadata().map(|meta| meta.is_file()))
                .unwrap_or(false)
    }
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "native host stdio metadata queries are fallible"
    )
)]
pub(super) fn is_other<V: VM + ?Sized>(vm: &V, stream: StdioStream) -> std::io::Result<bool> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, stream);
        Ok(true)
    }

    #[cfg(target_family = "unix")]
    {
        if stream.is_redirected(vm) {
            return Ok(true);
        }
        stream.with_borrowed_host_file(|file| {
            file.metadata()
                .map(|meta| !meta.is_file() && !meta.is_dir() && !meta.is_symlink())
        })
    }

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE,
        };

        if stream.is_redirected(vm) {
            return Ok(true);
        }
        match windows_host_file_type(stream) {
            FILE_TYPE_CHAR | FILE_TYPE_PIPE => Ok(true),
            FILE_TYPE_DISK => stream.with_borrowed_host_file(|file| {
                file.metadata()
                    .map(|meta| !meta.is_file() && !meta.is_dir() && !meta.is_symlink())
            }),
            _ => Err(std::io::Error::from_raw_os_error(6)),
        }
    }
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Win32 GetFileType on non-redirected host std handle"
)]
fn windows_host_file_type(stream: StdioStream) -> u32 {
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};

    let Ok(handle) = stream.host_handle() else {
        return FILE_TYPE_UNKNOWN;
    };
    // SAFETY: `handle` is a validated host standard handle.
    unsafe { GetFileType(handle) }
}

#[cfg_attr(
    not(target_os = "windows"),
    expect(
        clippy::unnecessary_wraps,
        reason = "Windows host stdio availability queries are fallible"
    )
)]
pub(super) fn available<V: VM + ?Sized>(vm: &V, stream: StdioStream) -> std::io::Result<i32> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, stream);
        Ok(0)
    }

    #[cfg(target_family = "unix")]
    {
        use std::io::Seek;
        use std::os::unix::fs::FileTypeExt;

        if stream.is_redirected(vm) {
            return Ok(0);
        }
        let avail = stream.with_borrowed_host_file(|file| {
            if let Ok(meta) = file.metadata() {
                if meta.is_file() {
                    return match file.stream_position() {
                        Ok(pos) => meta.len().saturating_sub(pos),
                        Err(_) => 0,
                    };
                }
                let kind = meta.file_type();
                if (kind.is_char_device() || kind.is_fifo() || kind.is_socket())
                    && let Some(bytes) = unix_fionread(stream.raw_fd())
                {
                    return bytes;
                }
            }
            0
        });
        Ok(i32::try_from(avail).unwrap_or(i32::MAX))
    }

    #[cfg(target_os = "windows")]
    {
        use std::io::{IsTerminal, Seek};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE,
        };

        if stream.is_redirected(vm) {
            return Ok(0);
        }
        match windows_host_file_type(stream) {
            FILE_TYPE_DISK => {
                let len = windows_host_size(stream)?;
                let pos = stream.with_borrowed_host_file(Seek::stream_position)?;
                let remaining = len.saturating_sub(pos);
                Ok(i32::try_from(remaining).unwrap_or(i32::MAX))
            }
            FILE_TYPE_CHAR if stream == StdioStream::Stdin && std::io::stdin().is_terminal() => {
                Ok(0)
            }
            FILE_TYPE_CHAR | FILE_TYPE_PIPE => {
                // Before JDK 24 only a broken pipe counted as EOF. In particular,
                // PeekNamedPipe on NUL failed with ERROR_INVALID_FUNCTION.
                let result = windows_pipe_available_handle(stream.host_handle()?);
                if vm.java_major_version() >= 24 {
                    Ok(result.unwrap_or(0))
                } else {
                    result
                }
            }
            _ => Ok(0),
        }
    }
}

#[cfg(target_family = "unix")]
#[expect(
    unsafe_code,
    reason = "POSIX FIONREAD ioctl for buffered bytes on non-regular fd"
)]
pub(super) fn unix_fionread(raw_fd: std::os::fd::RawFd) -> Option<u64> {
    let mut available: libc::c_int = 0;
    // SAFETY: `available` is valid writable storage for `FIONREAD`.
    let result = unsafe { libc::ioctl(raw_fd, libc::FIONREAD, &raw mut available) };
    (result >= 0).then(|| u64::try_from(available).unwrap_or(0))
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "Win32 PeekNamedPipe for buffered bytes on pipe handle"
)]
pub(super) fn windows_pipe_available_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> std::io::Result<i32> {
    use windows_sys::Win32::Foundation::ERROR_BROKEN_PIPE;
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;

    let mut total_avail = 0u32;
    // SAFETY: `handle` is an open handle and `total_avail` is valid writable storage.
    let ok = unsafe {
        PeekNamedPipe(
            handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &raw mut total_avail,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_BROKEN_PIPE.cast_signed()) {
            return Err(error);
        }
        return Ok(0);
    }
    Ok(i32::try_from(total_avail).unwrap_or(i32::MAX))
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unused_async,
        reason = "native path awaits writer flush before seeking"
    )
)]
pub(super) async fn seek<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    pos: SeekFrom,
) -> std::io::Result<u64> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, stream, pos);
        Err(illegal_seek())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        use std::io::Seek;

        if stream.is_redirected(vm) {
            return Err(illegal_seek());
        }
        let mut guard = if stream == StdioStream::Stdin || !is_regular_file(vm, stream) {
            None
        } else {
            Some(output_guard(vm, stream).await?)
        };
        if let Some(writer) = guard.as_mut() {
            writer.flush()?;
        }
        stream.with_borrowed_host_file(|file| file.seek(pos))
    }
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unused_async,
        reason = "native path awaits writer flush before truncating"
    )
)]
pub(super) async fn set_len<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    size: u64,
) -> std::io::Result<()> {
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, size);
        if stream == StdioStream::Stdin {
            Err(bad_file_descriptor())
        } else {
            Err(invalid_argument())
        }
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if stream.is_redirected(vm) {
            return if stream == StdioStream::Stdin {
                Err(bad_file_descriptor())
            } else {
                Err(invalid_argument())
            };
        }
        // A pipe does not support ftruncate. Do not queue behind a blocked
        // writer before asking the OS for the descriptor-specific error.
        if is_regular_file(vm, stream) {
            flush_writer(vm, stream).await?;
        }
        stream.with_borrowed_host_file(|file| file.set_len(size))
    }
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unused_async,
        reason = "native path awaits spawn_blocking host positional read"
    )
)]
pub(super) async fn read_at<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<usize> {
    if stream != StdioStream::Stdin {
        return Err(bad_file_descriptor());
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, buf, offset);
        Err(illegal_seek())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if stream.is_redirected(vm) {
            return Err(illegal_seek());
        }
        // Windows seek_read/seek_write move the shared cursor. Keep the same
        // lock as sequential I/O through the operation and cursor restoration.
        let guard = if is_regular_file(vm, stream) {
            Some(vm.stdin().lock_owned().await)
        } else {
            None
        };
        let mut buf_clone = vec![0u8; buf.len()];
        let (n, data) = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                stream.with_borrowed_host_file(|file| {
                    file.read_at(&mut buf_clone, offset).map(|n| (n, buf_clone))
                })
            }
            #[cfg(target_os = "windows")]
            {
                use std::io::Seek;
                use std::os::windows::fs::FileExt;
                stream.with_borrowed_host_file(|file| {
                    let saved_pos = file.stream_position()?;
                    let result = file.seek_read(&mut buf_clone, offset);
                    let restore = file.seek(SeekFrom::Start(saved_pos));
                    let n = result?;
                    restore?;
                    Ok((n, buf_clone))
                })
            }
        })
        .await
        .map_err(std::io::Error::other)??;

        let destination = buf
            .get_mut(..n)
            .ok_or_else(|| std::io::Error::other("stdio read_at destination buffer too small"))?;
        let source = data
            .get(..n)
            .ok_or_else(|| std::io::Error::other("stdio read_at source buffer too small"))?;
        destination.copy_from_slice(source);
        Ok(n)
    }
}

#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unused_async,
        reason = "native path awaits writer flush and spawn_blocking host positional write"
    )
)]
pub(super) async fn write_at<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
    buf: &[u8],
    offset: u64,
) -> std::io::Result<usize> {
    if stream == StdioStream::Stdin {
        return Err(bad_file_descriptor());
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, buf, offset);
        Err(illegal_seek())
    }

    #[cfg(not(target_family = "wasm"))]
    {
        if stream.is_redirected(vm) {
            return Err(illegal_seek());
        }
        let mut guard = if is_regular_file(vm, stream) {
            Some(output_guard(vm, stream).await?)
        } else {
            None
        };
        let buf_clone = buf.to_vec();
        tokio::task::spawn_blocking(move || {
            if let Some(writer) = guard.as_mut() {
                writer.flush()?;
            }
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                stream.with_borrowed_host_file(|file| file.write_at(&buf_clone, offset))
            }
            #[cfg(target_os = "windows")]
            {
                use std::io::Seek;
                use std::os::windows::fs::FileExt;
                stream.with_borrowed_host_file(|file| {
                    let saved_pos = file.stream_position()?;
                    let result = file.seek_write(&buf_clone, offset);
                    let restore = file.seek(SeekFrom::Start(saved_pos));
                    let n = result?;
                    restore?;
                    Ok(n)
                })
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn clone_file_handle<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
) -> std::io::Result<FileHandle> {
    if stream.is_redirected(vm) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "cannot duplicate redirected standard stream",
        ));
    }
    let std_file = stream.with_borrowed_host_file(|file| file.try_clone())?;

    let mode = if stream == StdioStream::Stdin {
        FileModeFlags::READ_ONLY
    } else {
        FileModeFlags::READ_WRITE
    };
    Ok(FileHandle::new(
        tokio::fs::File::from_std(std_file),
        append(vm, stream),
        mode,
    ))
}

#[cfg(target_os = "windows")]
pub(super) fn clone_file<V: VM + ?Sized>(
    vm: &V,
    stream: StdioStream,
) -> std::io::Result<tokio::fs::File> {
    Ok(clone_file_handle(vm, stream)?.file)
}
