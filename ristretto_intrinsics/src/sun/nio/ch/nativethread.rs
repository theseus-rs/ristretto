use ristretto_classfile::JAVA_17;
#[cfg(unix)]
use ristretto_classfile::JAVA_25;
#[cfg(not(windows))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::{Any, GreaterThan, LessThanOrEqual};
#[cfg(windows)]
use ristretto_classfile::{JAVA_21, VersionSpecification::Equal};
use ristretto_classloader::Value;
#[cfg(unix)]
use ristretto_classloader::{BorrowedReturn, BorrowedValue};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Error::InternalError, Parameters, Result, VM};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Default)]
struct NativeSignals {
    pending: Mutex<HashMap<i64, Arc<AtomicBool>>>,
}

impl NativeSignals {
    fn state(&self, id: i64) -> Result<Arc<AtomicBool>> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|error| InternalError(error.to_string()))?;
        Ok(pending
            .entry(id)
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone())
    }
}

fn thread_id<T: Thread + ?Sized>(thread: &T) -> Result<i64> {
    i64::try_from(thread.id()).map_err(|error| InternalError(error.to_string()))
}

fn signals<V: VM + ?Sized>(vm: &V) -> Result<Arc<NativeSignals>> {
    vm.resource_manager().get_or_init(NativeSignals::default)
}

/// Consumes a signal sent to the supplied Java thread.
pub(crate) fn take_signal<T: Thread + ?Sized>(thread: &T) -> Result<bool> {
    let vm = thread.vm()?;
    let state = signals(&*vm)?.state(thread_id(thread)?)?;
    Ok(state.swap(false, Ordering::AcqRel))
}

#[cfg(not(windows))]
#[intrinsic_method("sun/nio/ch/NativeThread.current()J", LessThanOrEqual(JAVA_17))]
pub fn current_native<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    current(&*thread)
}

// NativeThreadSet must be able to signal the carrier while a file operation
// is in a native call. Other users (in particular sockets) rely on the JDK's
// zero token on Windows and -1 sentinel for mounted virtual threads.
#[cfg(any(unix, windows))]
async fn registering_file_thread<T: Thread>(thread: &T) -> Result<bool> {
    use ristretto_types::Frame;
    Ok(thread
        .frames()
        .await?
        .iter()
        .rev()
        .any(|frame| frame.class().name() == "sun/nio/ch/NativeThreadSet"))
}

/// Zero-allocation synchronous fast path for `sun/nio/ch/NativeThread.current()J` on platform
/// threads (`logical_thread_id() == id()`).
///
/// # Errors
/// Never returns an error on the fast path.
#[cfg(unix)]
pub fn current_unix_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    _args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    if thread.logical_thread_id() != thread.id() {
        return Ok(None);
    }
    Ok(i64::try_from(thread.id()).ok().map(BorrowedReturn::Long))
}

#[cfg(unix)]
#[intrinsic_method(
    "sun/nio/ch/NativeThread.current()J",
    GreaterThanOrEqual(JAVA_25),
    fast_sync = current_unix_fast
)]
pub async fn current_unix<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    if thread.logical_thread_id() != thread.id() && !registering_file_thread(&*thread).await? {
        return Ok(Some(Value::Long(-1)));
    }
    current(&*thread)
}

#[cfg(windows)]
#[intrinsic_method("sun/nio/ch/NativeThread.current()J", Any)]
pub async fn current_windows<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    if registering_file_thread(&*thread).await? {
        current(&*thread)
    } else if thread.logical_thread_id() != thread.id() {
        Ok(Some(Value::Long(-1)))
    } else {
        Ok(Some(Value::Long(0)))
    }
}

#[cfg(windows)]
#[intrinsic_method("sun/nio/ch/NativeThread.currentNativeThread()J", Equal(JAVA_21))]
pub async fn current_native_thread<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    if registering_file_thread(&*thread).await? {
        current(&*thread)
    } else {
        Ok(Some(Value::Long(0)))
    }
}

#[cfg(windows)]
#[intrinsic_method("sun/nio/ch/NativeThread.isNativeThread(J)Z", GreaterThan(JAVA_17))]
pub fn is_native_thread<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(parameters.pop_long()? > 0)))
}

#[cfg(windows)]
#[intrinsic_method("sun/nio/ch/NativeThread.signal(J)V", GreaterThan(JAVA_17))]
pub fn signal_windows<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    signal(thread, parameters)
}

fn current<T: Thread>(thread: &T) -> Result<Option<Value>> {
    let id = thread_id(thread)?;
    let vm = thread.vm()?;
    let _ = signals(&*vm)?.state(id)?;
    Ok(Some(Value::Long(id)))
}

#[cfg(not(windows))]
#[intrinsic_method("sun/nio/ch/NativeThread.current0()J", GreaterThan(JAVA_17))]
pub fn current_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    current(&*thread)
}

#[cfg(not(windows))]
#[intrinsic_method("sun/nio/ch/NativeThread.init()V", Any)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/nio/ch/NativeThread.signal(J)V", LessThanOrEqual(JAVA_17))]
pub fn signal<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    if id != 0 {
        let vm = thread.vm()?;
        signals(&*vm)?.state(id)?.store(true, Ordering::Release);
    }
    Ok(None)
}

#[cfg(not(windows))]
#[intrinsic_method("sun/nio/ch/NativeThread.signal0(J)V", GreaterThan(JAVA_17))]
pub fn signal_0<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    signal(thread, parameters)
}

#[cfg(not(windows))]
#[intrinsic_method(
    "sun/nio/ch/NativeThread.supportPendingSignals0()Z",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn support_pending_signals_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_current() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let result = current(&*thread);
        assert!(result.is_ok());
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_current_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = current_0(thread, Parameters::default());
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_signal() {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
        let id = current(&*thread)
            .expect("current")
            .expect("id")
            .as_i64()
            .expect("long");
        signal(thread.clone(), Parameters::new(vec![Value::Long(id)])).expect("signal");
        assert!(take_signal(&*thread).expect("take signal"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_signal_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = signal_0(thread, Parameters::default());
        assert!(result.is_err());
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn test_support_pending_signals_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let value = support_pending_signals_0(thread, Parameters::default())?.expect("value");
        let value = value.as_bool().expect("bool");
        assert!(!value);
        Ok(())
    }
}
