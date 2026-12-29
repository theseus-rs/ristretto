use ahash::AHashMap;
use parking_lot::Mutex;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Handler constant representing Java-level signal dispatch (`Signal.handle` passes `2L`).
pub(crate) const JAVA_SIGNAL_HANDLER: i64 = 2;

/// Per-VM signal handler table stored inside `VM::resource_manager()`.
#[derive(Debug, Default)]
pub(crate) struct SignalState {
    handlers: Mutex<AHashMap<i32, i64>>,
}

/// Maps a POSIX / Windows signal name (without the `SIG` prefix) to its platform-accurate
/// numeric signal identifier, or `-1` if the signal is unknown on the current platform.
#[cfg(unix)]
#[must_use]
pub(crate) fn find_signal_number(name: &str) -> i32 {
    match name {
        "HUP" => libc::SIGHUP,
        "INT" => libc::SIGINT,
        "QUIT" => libc::SIGQUIT,
        "ILL" => libc::SIGILL,
        "TRAP" => libc::SIGTRAP,
        "ABRT" | "IOT" => libc::SIGABRT,
        "BUS" => libc::SIGBUS,
        "FPE" => libc::SIGFPE,
        "KILL" => libc::SIGKILL,
        "USR1" => libc::SIGUSR1,
        "SEGV" => libc::SIGSEGV,
        "USR2" => libc::SIGUSR2,
        "PIPE" => libc::SIGPIPE,
        "ALRM" => libc::SIGALRM,
        "TERM" => libc::SIGTERM,
        "CHLD" | "CLD" => libc::SIGCHLD,
        "CONT" => libc::SIGCONT,
        "STOP" => libc::SIGSTOP,
        "TSTP" => libc::SIGTSTP,
        "TTIN" => libc::SIGTTIN,
        "TTOU" => libc::SIGTTOU,
        "URG" => libc::SIGURG,
        "XCPU" => libc::SIGXCPU,
        "XFSZ" => libc::SIGXFSZ,
        "VTALRM" => libc::SIGVTALRM,
        "PROF" => libc::SIGPROF,
        "WINCH" => libc::SIGWINCH,
        "IO" => libc::SIGIO,
        "SYS" => libc::SIGSYS,
        #[cfg(any(
            target_os = "android",
            all(
                target_os = "linux",
                not(any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_arch = "mips32r6",
                    target_arch = "mips64r6",
                    target_arch = "sparc",
                    target_arch = "sparc64",
                ))
            )
        ))]
        "STKFLT" => libc::SIGSTKFLT,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "PWR" => libc::SIGPWR,
        #[cfg(any(target_os = "linux", target_os = "android"))]
        "POLL" => libc::SIGPOLL,
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        "EMT" => libc::SIGEMT,
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd"
        ))]
        "INFO" => libc::SIGINFO,
        _ => -1,
    }
}

/// Maps a Windows CRT signal name (without the `SIG` prefix) to its signal number, or `-1`.
#[cfg(windows)]
#[must_use]
pub(crate) fn find_signal_number(name: &str) -> i32 {
    match name {
        "INT" => 2,
        "ILL" => 4,
        "FPE" => 8,
        "SEGV" => 11,
        "TERM" => 15,
        "BREAK" => 21,
        "ABRT" => 22,
        _ => -1,
    }
}

/// Maps a POSIX signal name (without the `SIG` prefix) to its fallback signal number on non-Unix,
/// non-Windows targets (such as WASM), or `-1` if unknown.
#[cfg(not(any(unix, windows)))]
#[must_use]
pub(crate) fn find_signal_number(name: &str) -> i32 {
    match name {
        "HUP" => 1,
        "INT" => 2,
        "QUIT" => 3,
        "ILL" => 4,
        "TRAP" => 5,
        "ABRT" | "IOT" => 6,
        "BUS" => 7,
        "FPE" => 8,
        "KILL" => 9,
        "USR1" => 10,
        "SEGV" => 11,
        "USR2" => 12,
        "PIPE" => 13,
        "ALRM" => 14,
        "TERM" => 15,
        "CHLD" | "CLD" => 17,
        "CONT" => 18,
        "STOP" => 19,
        "TSTP" => 20,
        "TTIN" => 21,
        "TTOU" => 22,
        "URG" => 23,
        "XCPU" => 24,
        "XFSZ" => 25,
        "VTALRM" => 26,
        "PROF" => 27,
        "WINCH" => 28,
        "IO" | "POLL" => 29,
        "SYS" => 31,
        _ => -1,
    }
}

/// Returns `true` for signals reserved by the VM or OS that cannot be intercepted by Java handlers.
#[must_use]
const fn is_reserved_signal(signal: i32) -> bool {
    #[cfg(unix)]
    {
        matches!(
            signal,
            libc::SIGKILL
                | libc::SIGSTOP
                | libc::SIGSEGV
                | libc::SIGILL
                | libc::SIGFPE
                | libc::SIGBUS
        )
    }

    #[cfg(windows)]
    {
        // Windows HotSpot reserves FPE for the VM and BREAK for its console handler.
        matches!(signal, 8 | 21)
    }

    #[cfg(not(any(unix, windows)))]
    {
        matches!(signal, 4 | 7 | 8 | 9 | 11 | 19)
    }
}

/// Installs `handler` for `signal` in the VM's per-VM [`SignalState`] and returns the previous
/// handler value, or `-1` if the signal is invalid or reserved by the VM/OS.
pub(crate) fn install_signal_handler<V: VM>(vm: &V, signal: i32, handler: i64) -> Result<i64> {
    if signal <= 0 || is_reserved_signal(signal) {
        return Ok(-1);
    }
    let state = vm.resource_manager().get_or_init(SignalState::default)?;
    let mut handlers = state.handlers.lock();
    let previous = if handler == 0 {
        handlers.remove(&signal).unwrap_or(0)
    } else {
        handlers.insert(signal, handler).unwrap_or(0)
    };
    Ok(previous)
}

/// Dispatches a raised signal inside the current VM without sending a fatal OS signal to the host
/// process.
pub(crate) async fn dispatch_raised_signal<T: Thread + 'static>(
    thread: &Arc<T>,
    signal: i32,
    signal_class: &str,
) -> Result<()> {
    if signal <= 0 {
        return Ok(());
    }
    let vm = thread.vm()?;
    let state = vm.resource_manager().get_or_init(SignalState::default)?;
    let handler = state.handlers.lock().get(&signal).copied().unwrap_or(0);
    if handler == JAVA_SIGNAL_HANDLER {
        thread
            .invoke(signal_class, "dispatch(I)V", &[Value::Int(signal)])
            .await?;
    }
    Ok(())
}

#[intrinsic_method(
    "jdk/internal/misc/Signal.findSignal0(Ljava/lang/String;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn find_signal_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signal_name_val = parameters.pop()?;
    if signal_name_val.is_null() {
        return Err(NullPointerException(Some("signal name is null".to_string())).into());
    }
    let signal_name = signal_name_val.as_string()?;
    Ok(Some(Value::Int(find_signal_number(&signal_name))))
}

#[intrinsic_method("jdk/internal/misc/Signal.handle0(IJ)J", GreaterThanOrEqual(JAVA_11))]
pub fn handle_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handler = parameters.pop_long()?;
    let signal = parameters.pop_int()?;
    let vm = thread.vm()?;
    let previous = install_signal_handler(&*vm, signal, handler)?;
    Ok(Some(Value::Long(previous)))
}

#[intrinsic_method("jdk/internal/misc/Signal.raise0(I)V", GreaterThanOrEqual(JAVA_11))]
pub async fn raise_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signal = parameters.pop_int()?;
    dispatch_raised_signal(&thread, signal, "jdk/internal/misc/Signal").await?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_find_signal_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let signal_name = "INT".to_object(&thread).await?;
        let value = find_signal_0(thread.clone(), Parameters::new(vec![signal_name]))?;
        assert_eq!(value, Some(Value::Int(2)));

        let unknown = "DOES_NOT_EXIST".to_object(&thread).await?;
        let value = find_signal_0(thread, Parameters::new(vec![unknown]))?;
        assert_eq!(value, Some(Value::Int(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_handle_0_tracks_previous_and_rejects_reserved() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let usr1 = find_signal_number("USR1");
        if usr1 > 0 {
            let prev = handle_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(usr1), Value::Long(JAVA_SIGNAL_HANDLER)]),
            )?;
            assert_eq!(prev, Some(Value::Long(0)));

            let prev = handle_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(usr1), Value::Long(1)]),
            )?;
            assert_eq!(prev, Some(Value::Long(JAVA_SIGNAL_HANDLER)));

            let prev = handle_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(usr1), Value::Long(0)]),
            )?;
            assert_eq!(prev, Some(Value::Long(1)));
        }

        let fpe = find_signal_number("FPE");
        let reserved = handle_0(
            thread,
            Parameters::new(vec![Value::Int(fpe), Value::Long(JAVA_SIGNAL_HANDLER)]),
        )?;
        assert_eq!(reserved, Some(Value::Long(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_raise_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = raise_0(thread, Parameters::new(vec![Value::Int(0)])).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_find_signal_all_names_and_null_and_dispatch() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        // Null name throws NPE
        let null_res = find_signal_0(thread.clone(), Parameters::new(vec![Value::Object(None)]));
        assert!(matches!(
            null_res,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));

        // Cover all Unix signal names
        #[cfg(unix)]
        for name in [
            "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "IOT", "BUS", "FPE", "KILL", "USR1",
            "SEGV", "USR2", "PIPE", "ALRM", "TERM", "CHLD", "CLD", "CONT", "STOP", "TSTP", "TTIN",
            "TTOU", "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "SYS",
        ] {
            assert!(
                find_signal_number(name) > 0,
                "expected positive signal for {name}"
            );
        }
        #[cfg(target_os = "linux")]
        for name in ["STKFLT", "PWR", "POLL"] {
            assert!(
                find_signal_number(name) > 0,
                "expected positive signal for {name}"
            );
        }
        assert_eq!(find_signal_number("UNKNOWN_SIG"), -1);

        // handle_0 with non-positive signal => -1
        assert_eq!(
            handle_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(0), Value::Long(1)])
            )?,
            Some(Value::Long(-1))
        );

        // raise_0 with unregistered positive signal is a no-op
        let usr2 = find_signal_number("USR2");
        if usr2 > 0 {
            assert_eq!(
                raise_0(thread.clone(), Parameters::new(vec![Value::Int(usr2)])).await?,
                None
            );
            // Register JAVA_SIGNAL_HANDLER and raise to exercise dispatch path
            handle_0(
                thread.clone(),
                Parameters::new(vec![Value::Int(usr2), Value::Long(JAVA_SIGNAL_HANDLER)]),
            )?;
            let _ = raise_0(thread, Parameters::new(vec![Value::Int(usr2)])).await;
        }
        Ok(())
    }
}
