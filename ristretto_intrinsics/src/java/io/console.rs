use crate::jdk::internal::io::jdkconsoleimpl;
use ristretto_classfile::VersionSpecification::{GreaterThanOrEqual, LessThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
#[cfg(not(target_family = "wasm"))]
use std::io::IsTerminal;
use std::sync::Arc;

/// Bitmask constants matching `java.io.Console.TTY_*_MASK`.
#[cfg(not(target_family = "wasm"))]
const TTY_STDIN_MASK: i32 = 0x0000_0001;
#[cfg(not(target_family = "wasm"))]
const TTY_STDOUT_MASK: i32 = 0x0000_0002;
#[cfg(not(target_family = "wasm"))]
const TTY_STDERR_MASK: i32 = 0x0000_0004;

/// Toggles terminal echo on standard input and returns the previous echo state.
#[intrinsic_method("java/io/Console.echo(Z)Z", LessThanOrEqual(JAVA_17))]
pub fn echo<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let on: bool = parameters.pop_bool()?;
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
#[intrinsic_method("java/io/Console.istty()Z", LessThanOrEqual(JAVA_11))]
pub fn istty<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let is_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        Ok(Some(Value::from(is_terminal)))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Some(Value::from(false)))
    }
}

/// Returns a bitmask describing which standard streams are attached to a terminal.
///
/// - Bit 0 (`0x1`): standard input
/// - Bit 1 (`0x2`): standard output
/// - Bit 2 (`0x4`): standard error
#[intrinsic_method("java/io/Console.ttyStatus()I", GreaterThanOrEqual(JAVA_17))]
pub fn tty_status<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let mut status = 0i32;
        if std::io::stdin().is_terminal() {
            status |= TTY_STDIN_MASK;
        }
        if std::io::stdout().is_terminal() {
            status |= TTY_STDOUT_MASK;
        }
        if std::io::stderr().is_terminal() {
            status |= TTY_STDERR_MASK;
        }
        Ok(Some(Value::from(status)))
    }
    #[cfg(target_family = "wasm")]
    {
        Ok(Some(Value::from(0i32)))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_echo() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await.expect("thread");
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
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let value = encoding(thread, Parameters::default())
            .await?
            .expect("encoding");
        let charset = value.as_string()?;
        assert_ne!(charset, "");
        Ok(())
    }

    #[tokio::test]
    async fn test_tty_status() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let value = tty_status(thread, Parameters::default())?.expect("tty_status");
        let status = value.as_i32()?;
        let mut expected = 0i32;
        if std::io::stdin().is_terminal() {
            expected |= TTY_STDIN_MASK;
        }
        if std::io::stdout().is_terminal() {
            expected |= TTY_STDOUT_MASK;
        }
        if std::io::stderr().is_terminal() {
            expected |= TTY_STDERR_MASK;
        }
        assert_eq!(expected, status);
        assert_eq!(
            0,
            status & !(TTY_STDIN_MASK | TTY_STDOUT_MASK | TTY_STDERR_MASK)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_istty() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = istty(thread, Parameters::default())?.expect("istty");
        let is_tty = result.as_bool()?;
        let expected_is_terminal =
            std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
        assert_eq!(expected_is_terminal, is_tty);
        Ok(())
    }
}
