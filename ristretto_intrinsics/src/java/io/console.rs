use crate::jdk::internal::io::jdkconsoleimpl;
use ristretto_classfile::VersionSpecification::{GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Bitmask constants matching `java.io.Console.TTY_*_MASK`.
const TTY_STDIN_MASK: i32 = 0x0000_0001;
const TTY_STDOUT_MASK: i32 = 0x0000_0002;
#[cfg(not(target_family = "wasm"))]
const TTY_STDERR_MASK: i32 = 0x0000_0004;

fn host_tty_status<V: VM + ?Sized>(vm: &V) -> i32 {
    #[cfg(all(target_family = "unix", not(target_family = "wasm")))]
    {
        use std::io::IsTerminal;
        let mut bits = 0i32;
        if !vm.is_stdin_redirected() && std::io::stdin().is_terminal() {
            bits |= TTY_STDIN_MASK;
        }
        if !vm.is_stdout_redirected() && std::io::stdout().is_terminal() {
            bits |= TTY_STDOUT_MASK;
        }
        if !vm.is_stderr_redirected() && std::io::stderr().is_terminal() {
            bits |= TTY_STDERR_MASK;
        }
        bits
    }

    #[cfg(target_os = "windows")]
    {
        #[expect(unsafe_code, reason = "Win32 console standard-handle TTY check")]
        fn is_win_console_handle(std_handle: u32) -> bool {
            use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType};
            use windows_sys::Win32::System::Console::GetStdHandle;

            // SAFETY: `GetStdHandle` and `GetFileType` are safe to query on standard handle IDs.
            unsafe {
                let handle = GetStdHandle(std_handle);
                !handle.is_null()
                    && handle != INVALID_HANDLE_VALUE
                    && GetFileType(handle) == FILE_TYPE_CHAR
            }
        }
        use windows_sys::Win32::System::Console::{
            STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        let mut bits = 0i32;
        if !vm.is_stdin_redirected() && is_win_console_handle(STD_INPUT_HANDLE) {
            bits |= TTY_STDIN_MASK;
        }
        if !vm.is_stdout_redirected() && is_win_console_handle(STD_OUTPUT_HANDLE) {
            bits |= TTY_STDOUT_MASK;
        }
        if !vm.is_stderr_redirected() && is_win_console_handle(STD_ERROR_HANDLE) {
            bits |= TTY_STDERR_MASK;
        }
        bits
    }

    #[cfg(target_family = "wasm")]
    {
        let _ = vm;
        0
    }
}

/// Toggles terminal echo on standard input and returns the previous echo state.
#[intrinsic_method("java/io/Console.echo(Z)Z", LessThanOrEqual(JAVA_17))]
pub fn echo<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on = parameters.pop_bool()?;
    let previous = jdkconsoleimpl::set_echo(on)?;
    Ok(Some(Value::from(previous)))
}

/// Returns the platform console charset name.
#[intrinsic_method(
    "java/io/Console.encoding()Ljava/lang/String;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn encoding<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let charset = console_encoding(&thread)?;
    let value = charset.to_object(&thread).await?;
    Ok(Some(value))
}

#[cfg(target_os = "windows")]
#[expect(unsafe_code)]
fn console_encoding<T: Thread + 'static>(thread: &Arc<T>) -> Result<String> {
    use windows_sys::Win32::System::Console::GetConsoleCP;

    // SAFETY: `GetConsoleCP` takes no arguments and queries the active input console code page.
    let code_page = unsafe { GetConsoleCP() };
    let charset = match code_page {
        0 => property_console_encoding(thread)?,
        65001 => "UTF-8".to_string(),
        874 => "ms874".to_string(),
        932 => "ms932".to_string(),
        936 => "ms936".to_string(),
        949 => "ms949".to_string(),
        950 => "ms950".to_string(),
        1250..=1258 => format!("windows-{code_page}"),
        cp => format!("cp{cp}"),
    };
    Ok(charset)
}

#[cfg(not(target_os = "windows"))]
fn console_encoding<T: Thread + 'static>(thread: &Arc<T>) -> Result<String> {
    property_console_encoding(thread)
}

fn property_console_encoding<T: Thread + 'static>(thread: &Arc<T>) -> Result<String> {
    let vm = thread.vm()?;
    let properties = vm.system_properties();
    for key in ["stdout.encoding", "sun.stdout.encoding", "file.encoding"] {
        if let Some(value) = properties.get(key)
            && !value.is_empty()
        {
            return Ok(value.clone());
        }
    }
    Ok("UTF-8".to_string())
}

/// Returns `true` when both standard input and standard output are attached to a terminal.
#[intrinsic_method("java/io/Console.istty()Z", LessThanOrEqual(JAVA_21))]
pub fn istty<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let bits = host_tty_status(vm.as_ref());
    let both = (bits & (TTY_STDIN_MASK | TTY_STDOUT_MASK)) == (TTY_STDIN_MASK | TTY_STDOUT_MASK);
    Ok(Some(Value::from(both)))
}

/// Returns a bitmask describing which standard streams are attached to a terminal.
///
/// - Bit 0 (`0x1`): standard input
/// - Bit 1 (`0x2`): standard output
/// - Bit 2 (`0x4`): standard error
#[intrinsic_method("java/io/Console.ttyStatus()I", GreaterThanOrEqual(JAVA_17))]
pub fn tty_status<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::from(host_tty_status(vm.as_ref()))))
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_echo() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_bool(true);
        // When stdin is not attached to a TTY (e.g., CI), the underlying syscall returns an
        // IOException; otherwise it returns the previous boolean echo state.
        match echo(thread, parameters) {
            Ok(Some(value)) => {
                let _ = value.as_bool()?;
            }
            Ok(None) => panic!("expected a boolean value"),
            Err(error) => {
                assert!(
                    error.to_string().contains("tcgetattr")
                        || error.to_string().contains("GetConsoleMode")
                        || error.to_string().contains("GetStdHandle"),
                    "unexpected echo error: {error}"
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_encoding() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let value = encoding(thread, Parameters::default())
            .await?
            .expect("encoding");
        let charset = value.as_string()?;
        assert_ne!(charset, "");
        Ok(())
    }

    #[tokio::test]
    async fn test_tty_status_and_istty_consistency() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let status = tty_status(Arc::clone(&thread), Parameters::default())?
            .expect("tty_status")
            .as_i32()?;
        assert_eq!(
            0,
            status & !(TTY_STDIN_MASK | TTY_STDOUT_MASK | TTY_STDERR_MASK)
        );
        let is_tty = istty(thread, Parameters::default())?
            .expect("istty")
            .as_bool()?;
        assert_eq!(
            is_tty,
            (status & (TTY_STDIN_MASK | TTY_STDOUT_MASK)) == (TTY_STDIN_MASK | TTY_STDOUT_MASK)
        );
        Ok(())
    }
}
