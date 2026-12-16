//! Wake channel syscalls on their registered native thread. Configured
//! streams may be opaque Rust readers and writers that ignore OS interrupts.
//! Keep one worker per such stream, independent of the Tokio blocking pool.
use super::nativethread;
use parking_lot::Mutex;
use ristretto_types::Thread;
use std::io;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tokio::sync::oneshot;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix::{Target, WakeSignal};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::Target;

#[derive(Default)]
enum Worker {
    #[default]
    Waiting,
    Running(Option<Target>),
    BufferedRead(Option<Target>),
    BufferedWrite(Option<Target>, oneshot::Sender<usize>, usize),
    Flushing(oneshot::Sender<usize>, usize),
    Cancelled,
    Finished,
}

/// Phase transitions reported by a [`StreamWorker`] write job.
#[derive(Clone, Copy)]
pub(crate) enum WritePhase {
    /// Enter a cancellable flush phase reporting `usize` accepted bytes on cancel.
    Flushing(usize),
    /// Leave a pre-flush phase and return to `Running`.
    Resume,
    /// Enter a potentially uncooperative write phase for `usize` submitted bytes.
    Writing(usize),
    /// Leave the write phase, returning `Ok(true)` if the caller already detached.
    FinishWrite,
}

tokio::task_local! {
    static CURRENT: Arc<Mutex<Worker>>;
}

struct Registration {
    worker: Arc<Mutex<Worker>>,
    #[cfg(unix)]
    _signal: Option<WakeSignal>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        *self.worker.lock() = Worker::Finished;
    }
}

pub(crate) fn in_channel() -> bool {
    CURRENT.try_with(|_| ()).is_ok()
}

/// When the embedding application owns every wake signal, a blocking
/// pipe write must be bounded by a readiness check instead.
#[cfg(unix)]
pub(crate) fn needs_poll() -> bool {
    in_channel() && !WakeSignal::available()
}

impl Registration {
    fn start(worker: Arc<Mutex<Worker>>, buffered_read: bool) -> io::Result<Self> {
        #[cfg(unix)]
        let signal = match WakeSignal::acquire() {
            Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
            result => Some(result?),
        };
        #[cfg(unix)]
        let target = signal.as_ref().map(WakeSignal::target);
        #[cfg(windows)]
        let target = Some(Target::current());
        {
            let mut state = worker.lock();
            if matches!(*state, Worker::Cancelled) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            *state = if buffered_read {
                Worker::BufferedRead(target)
            } else {
                Worker::Running(target)
            };
        }
        Ok(Self {
            worker,
            #[cfg(unix)]
            _signal: signal,
        })
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// A buffered writer can retry EINTR indefinitely inside flush. Isolate it
/// from the Tokio pool so runtime shutdown never waits for a pipe to drain.
/// The owned writer guard limits each stream to one job, including after close.
#[derive(Default)]
pub(crate) struct StreamWorker(Mutex<Option<mpsc::Sender<Job>>>);

impl StreamWorker {
    fn submit(&self, mut job: Job) -> io::Result<()> {
        let mut sender = self.0.lock();
        if let Some(tx) = sender.as_ref() {
            match tx.send(job) {
                Ok(()) => return Ok(()),
                Err(err) => job = err.0,
            }
        }
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("stdio".into())
            .spawn(move || {
                job();
                while let Ok(job) = rx.recv() {
                    job();
                }
            })?;
        *sender = Some(tx);
        Ok(())
    }

    pub(crate) async fn run(
        &self,
        operation: impl FnOnce(&mut dyn FnMut(WritePhase) -> io::Result<bool>) -> io::Result<usize>
        + Send
        + 'static,
    ) -> io::Result<usize> {
        let Ok(worker) = CURRENT.try_with(Arc::clone) else {
            return blocking(move || operation(&mut |_| Ok(false))).await;
        };
        let (done, result) = oneshot::channel();
        let (cancel, interrupted) = oneshot::channel();
        self.submit(Box::new(move || {
            let mut cancel = Some(cancel);
            let mut running = None;
            let result = Registration::start(worker.clone(), false).and_then(|_registration| {
                operation(&mut |phase| {
                    let mut state = worker.lock();
                    match phase {
                        WritePhase::Flushing(count) => {
                            let tx = cancel
                                .take()
                                .ok_or_else(|| io::Error::other("nested flush"))?;
                            running =
                                Some(std::mem::replace(&mut *state, Worker::Flushing(tx, count)));
                            Ok(false)
                        }
                        WritePhase::Resume => {
                            let target = running
                                .take()
                                .ok_or_else(|| io::Error::other("missing worker"))?;
                            let Worker::Flushing(tx, _) = std::mem::replace(&mut *state, target)
                            else {
                                *state = Worker::Cancelled;
                                return Err(io::ErrorKind::Interrupted.into());
                            };
                            cancel = Some(tx);
                            Ok(false)
                        }
                        WritePhase::Writing(total) => {
                            let Worker::Running(target) = *state else {
                                return Err(io::ErrorKind::Interrupted.into());
                            };
                            let tx = cancel
                                .take()
                                .ok_or_else(|| io::Error::other("nested write"))?;
                            running = Some(Worker::Running(target));
                            *state = Worker::BufferedWrite(target, tx, total);
                            Ok(false)
                        }
                        WritePhase::FinishWrite => {
                            let target = running
                                .take()
                                .ok_or_else(|| io::Error::other("missing worker"))?;
                            let Worker::BufferedWrite(_, tx, _) =
                                std::mem::replace(&mut *state, target)
                            else {
                                *state = Worker::Cancelled;
                                return Ok(true);
                            };
                            cancel = Some(tx);
                            Ok(false)
                        }
                    }
                })
            });
            let _ = done.send(result);
        }))?;
        tokio::select! {
            result = result => result.map_err(io::Error::other)?,
            Ok(count) = interrupted => {
                if count == 0 {
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(count)
                }
            }
        }
    }
}

/// An arbitrary Read can block on a condition variable or retry EINTR. Keep
/// its receiver in the VM, not in the cancelled task. The next read collects
/// any late bytes before issuing another request, even for a smaller buffer.
#[derive(Default)]
pub(crate) struct InputWorker {
    worker: StreamWorker,
    pending: tokio::sync::Mutex<PendingRead>,
}

#[derive(Default)]
pub(crate) struct PendingRead {
    request: Option<oneshot::Receiver<io::Result<Vec<u8>>>>,
    remaining: io::Cursor<Vec<u8>>,
}

impl PendingRead {
    /// Expose up to one request's bytes while the caller holds the input
    /// lock. A short transfer leaves its unwritten suffix for the next read.
    pub(crate) fn bytes(&mut self, limit: usize) -> io::Result<&[u8]> {
        use std::io::BufRead;
        let bytes = self.remaining.fill_buf()?;
        Ok(bytes.get(..limit).unwrap_or(bytes))
    }

    pub(crate) fn consume(&mut self, n: usize) {
        use std::io::BufRead;
        self.remaining.consume(n);
        if self.remaining.position() == self.remaining.get_ref().len() as u64 {
            self.remaining = io::Cursor::default();
        }
    }
}

impl InputWorker {
    pub(crate) async fn read(
        &self,
        reader: Arc<tokio::sync::Mutex<dyn io::Read + Send + Sync>>,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        use std::io::Read;
        let mut pending = self.fill(reader, buf.len()).await?;
        let n = pending.bytes(buf.len())?.read(buf)?;
        pending.consume(n);
        Ok(n)
    }

    pub(crate) async fn fill(
        &self,
        reader: Arc<tokio::sync::Mutex<dyn io::Read + Send + Sync>>,
        length: usize,
    ) -> io::Result<tokio::sync::MutexGuard<'_, PendingRead>> {
        let mut pending = self.pending.lock().await;
        if !pending.bytes(length)?.is_empty() || length == 0 {
            return Ok(pending);
        }
        loop {
            let previous = pending.request.is_some();
            if !previous {
                let mut reader = reader.clone().lock_owned().await;
                let worker = CURRENT.try_with(Arc::clone).ok();
                let (done, result) = oneshot::channel();
                self.worker.submit(Box::new(move || {
                    let result = (|| {
                        let _registration =
                            worker.map(|w| Registration::start(w, true)).transpose()?;
                        let mut bytes = vec![0; length];
                        let n = reader.read(&mut bytes)?;
                        bytes.truncate(n);
                        Ok(bytes)
                    })();
                    drop(reader);
                    let _ = done.send(result);
                }))?;
                pending.request = Some(result);
            }
            let request = pending
                .request
                .as_mut()
                .ok_or_else(|| io::Error::other("missing stdin request"))?;
            let result = request.await;
            pending.request = None;
            let result = result.map_err(io::Error::other)?;
            match result {
                Err(e) if e.kind() == io::ErrorKind::Interrupted && (previous || !in_channel()) => {
                }
                Err(e) => return Err(e),
                Ok(mut bytes) => {
                    if bytes.len() < bytes.capacity() / 2 {
                        bytes.shrink_to_fit();
                    }
                    pending.remaining = io::Cursor::new(bytes);
                    return Ok(pending);
                }
            }
        }
    }
}

/// Register only the blocking section. A queued task cancelled before it
/// starts must never read or write, even if the blocking pool is saturated.
pub(crate) async fn blocking<R: Send + 'static>(
    operation: impl FnOnce() -> io::Result<R> + Send + 'static,
) -> io::Result<R> {
    let worker = CURRENT.try_with(Arc::clone).ok();
    tokio::task::spawn_blocking(move || {
        let _registration = worker
            .map(|worker| Registration::start(worker, false))
            .transpose()?;
        operation()
    })
    .await
    .map_err(io::Error::other)?
}

pub(super) async fn run<T: Thread, R>(
    thread: &T,
    operation: impl Future<Output = io::Result<R>>,
    closed: impl Fn() -> bool,
) -> io::Result<R> {
    let worker = Arc::new(Mutex::new(Worker::Waiting));
    let mut operation = std::pin::pin!(CURRENT.scope(worker.clone(), operation));
    let mut cancelled = false;
    let mut attempts = 0;
    loop {
        if cancelled || nativethread::take_signal(thread).map_err(io::Error::other)? || closed() {
            cancelled = true;
            let mut state = worker.lock();
            match *state {
                Worker::Waiting | Worker::Cancelled => {
                    *state = Worker::Cancelled;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                // A write may already have delivered bytes. Even a writer
                // that ignores cancellation must return its actual count.
                Worker::Running(Some(target)) => target.interrupt(),
                Worker::Running(None) | Worker::Finished => {}
                Worker::BufferedRead(target) => {
                    // Prefer a real interrupted syscall (which releases the
                    // guard immediately). A custom stream may never cooperate.
                    if attempts == 4 || target.is_none() {
                        *state = Worker::Cancelled;
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    if let Some(target) = target {
                        target.interrupt();
                    }
                    attempts += 1;
                }
                Worker::BufferedWrite(target, _, _) => {
                    // Prefer interrupting cooperative OS writers (and allow slow
                    // custom writers to report actual partial progress), but detach
                    // uncooperative writers so channel close cannot stall forever.
                    if attempts >= 32 {
                        if let Worker::BufferedWrite(_, tx, total) =
                            std::mem::replace(&mut *state, Worker::Cancelled)
                        {
                            let _ = tx.send(total);
                        }
                    } else {
                        if let Some(target) = target {
                            target.interrupt();
                        }
                        attempts += 1;
                    }
                }
                Worker::Flushing(..) => {
                    // Preserve accepted bytes. A cancelled pre-flush may
                    // finish later, but it must never start the new write.
                    if let Worker::Flushing(tx, count) =
                        std::mem::replace(&mut *state, Worker::Cancelled)
                    {
                        let _ = tx.send(count);
                    }
                }
            }
        }
        // Retry if the first signal arrived just before the syscall. Always
        // collect the result, including partial progress, before returning.
        if let Ok(result) = tokio::time::timeout(Duration::from_millis(25), &mut operation).await {
            #[cfg(windows)]
            if cancelled
                && result
                    .as_ref()
                    .is_err_and(|error| error.raw_os_error() == Some(995))
            {
                // ERROR_OPERATION_ABORTED after CancelSynchronousIo.
                return Err(io::ErrorKind::Interrupted.into());
            }
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn completed_reads_release_staging_buffers() -> io::Result<()> {
        let input = InputWorker::default();
        let reader = Arc::new(tokio::sync::Mutex::new(io::Cursor::new(b"X")));
        let mut buf = vec![0; 1024 * 1024];
        assert_eq!(input.read(reader.clone(), &mut buf).await?, 1);
        let after_byte = input.pending.lock().await.remaining.get_ref().capacity();
        assert_eq!(input.read(reader, &mut buf).await?, 0);
        let after_eof = input.pending.lock().await.remaining.get_ref().capacity();
        assert_eq!((after_byte, after_eof), (0, 0));
        Ok(())
    }
}
