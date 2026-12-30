//! Ristretto `keytool` CLI entry point.

#![forbid(unsafe_code)]
// Nightly build-std targets need more depth to resolve the VM thread and frame bounds.
#![recursion_limit = "256"]
#![expect(
    clippy::print_stderr,
    reason = "CLI prints launcher and VM errors to stderr"
)]

mod logging;

use ristretto_keytool::{
    ConfigurationBuilder, KeyTool, KeyToolError, apply_vm_options, split_vm_options,
};
use ristretto_vm::ClassPath;
use std::env;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::ExitCode;

#[cfg(any(
    target_family = "wasm",
    target_endian = "big",
    target_os = "dragonfly",
    target_arch = "mips",
    target_arch = "mips64"
))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    common_main().await
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    not(target_os = "dragonfly"),
    not(any(target_arch = "mips", target_arch = "mips64"))
))]
#[tokio::main]
async fn main() -> ExitCode {
    common_main().await
}

async fn common_main() -> ExitCode {
    if let Err(error) = logging::initialize() {
        eprintln!("{error}");
        return ExitCode::from(1);
    }

    let raw_arguments = env::args_os().skip(1).collect::<Vec<_>>();
    let parsed = match split_vm_options(&raw_arguments) {
        Ok(parsed) => parsed,
        Err(error) => return keytool_error_exit_code(&error),
    };

    let mut configuration = ConfigurationBuilder::new();
    // Complex JDK tool paths can expose JIT state issues on Windows; keep the CLI on the
    // interpreter there until the Cranelift ABI boundary is reliable.
    if cfg!(target_os = "windows") {
        configuration = configuration.interpreted(true);
    }
    if let Ok(java_version) = env::var("JAVA_VERSION") {
        configuration = configuration.java_version(java_version);
    }
    if let Some(class_path) = env::var_os("CLASSPATH") {
        configuration = configuration
            .class_path(launcher_class_path(&class_path))
            .add_system_property("env.class.path", class_path.to_string_lossy());
    }
    configuration = match apply_vm_options(configuration, &parsed.vm_options) {
        Ok(configuration) => configuration,
        Err(error) => return keytool_error_exit_code(&error),
    };

    let configuration = match configuration.build() {
        Ok(configuration) => configuration,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };

    let keytool = match KeyTool::new(configuration).await {
        Ok(keytool) => keytool,
        Err(error) => return keytool_error_exit_code(&error),
    };

    let result = keytool.execute(&parsed.tool_arguments).await;
    if let Err(shutdown_error) = keytool.shutdown().await
        && result.is_ok()
    {
        return keytool_error_exit_code(&shutdown_error);
    }

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => keytool_error_exit_code(&error),
    }
}

fn launcher_class_path(value: &OsStr) -> ClassPath {
    #[cfg(target_os = "wasi")]
    let entries: Vec<PathBuf> = value
        .to_string_lossy()
        .split(':')
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect();
    #[cfg(not(target_os = "wasi"))]
    let entries: Vec<PathBuf> = env::split_paths(value)
        .filter(|path| !path.as_os_str().is_empty())
        .collect();
    ClassPath::from(&entries)
}

fn keytool_error_exit_code(error: &KeyToolError) -> ExitCode {
    if matches!(
        error,
        KeyToolError::InvalidVmOption(_) | KeyToolError::Vm(_) | KeyToolError::UnknownExitCode(_)
    ) {
        eprintln!("{error}");
    }
    u8::try_from(error.exit_code()).map_or_else(|_| ExitCode::from(1), ExitCode::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_launcher_class_path() {
        let separator = if cfg!(windows) { ";" } else { ":" };
        let empty = launcher_class_path(OsStr::new(""));
        assert_eq!(0, empty.iter().count());

        let combined = format!("a.jar{separator}{separator}b.jar");
        let parsed = launcher_class_path(OsStr::new(&combined));
        assert_eq!(2, parsed.iter().count());
    }

    #[test]
    fn test_keytool_error_exit_code() {
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!("{:?}", keytool_error_exit_code(&KeyToolError::Error))
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!(
                "{:?}",
                keytool_error_exit_code(&KeyToolError::InvalidVmOption("bad".to_string()))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!(
                "{:?}",
                keytool_error_exit_code(&KeyToolError::Vm(ristretto_vm::Error::InternalError(
                    "boom".to_string()
                )))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(7)),
            format!(
                "{:?}",
                keytool_error_exit_code(&KeyToolError::Vm(ristretto_vm::Error::Exit(7)))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(42)),
            format!(
                "{:?}",
                keytool_error_exit_code(&KeyToolError::UnknownExitCode(42))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!(
                "{:?}",
                keytool_error_exit_code(&KeyToolError::UnknownExitCode(-1))
            )
        );
    }
}
