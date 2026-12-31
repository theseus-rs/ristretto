//! Ristretto `jshell` CLI entry point.

#![forbid(unsafe_code)]
// Nightly build-std targets need more depth to resolve the VM thread and frame bounds.
#![recursion_limit = "256"]
#![expect(clippy::print_stderr, reason = "CLI prints jshell errors to stderr")]

mod logging;

use ristretto_jshell::{
    ConfigurationBuilder, JShell, JShellError, apply_vm_options, split_cli_arguments,
};
use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let runtime = match build_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Failed to initialize runtime: {error}");
            return ExitCode::from(1);
        }
    };
    let exit_code = runtime.block_on(common_main());
    // JShell's daemon input reader (`StopDetectingInputStream`) can remain blocked inside a
    // `spawn_blocking` stdin `read(0)` after `/exit` completes. Dropping a Tokio runtime waits
    // indefinitely for blocking pool threads; shut down in the background after `jshell.shutdown()`
    // has already waited for non-daemon Java threads and shutdown hooks.
    runtime.shutdown_background();
    exit_code
}

#[cfg(any(
    target_family = "wasm",
    target_endian = "big",
    target_os = "dragonfly",
    target_arch = "mips",
    target_arch = "mips64"
))]
fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    not(target_os = "dragonfly"),
    not(any(target_arch = "mips", target_arch = "mips64"))
))]
fn build_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
}

async fn common_main() -> ExitCode {
    if let Err(error) = logging::initialize() {
        eprintln!("{error}");
        return ExitCode::from(1);
    }

    let raw_arguments = env::args_os().skip(1).collect::<Vec<_>>();
    let split = match split_cli_arguments(&raw_arguments) {
        Ok(split) => split,
        Err(error) => return jshell_error_exit_code(&error),
    };

    let mut configuration = ConfigurationBuilder::new();
    if let Ok(java_version) = env::var("JAVA_VERSION") {
        configuration = configuration.java_version(java_version);
    }
    if let Some(class_path) = env::var_os("CLASSPATH") {
        configuration =
            configuration.add_system_property("env.class.path", class_path.to_string_lossy());
    }
    configuration = match apply_vm_options(configuration, &split.vm_options) {
        Ok(configuration) => configuration,
        Err(error) => return jshell_error_exit_code(&error),
    };

    let configuration = match configuration.build() {
        Ok(configuration) => configuration,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };

    let jshell = match JShell::new(configuration).await {
        Ok(jshell) => jshell,
        Err(error) => return jshell_error_exit_code(&error),
    };

    let result = jshell.run(&split.jshell_arguments).await;
    let _ = jshell.shutdown().await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => jshell_error_exit_code(&error),
    }
}

fn jshell_error_exit_code(error: &JShellError) -> ExitCode {
    if matches!(error, JShellError::InvalidArguments(_) | JShellError::Vm(_)) {
        eprintln!("{error}");
    }
    u8::try_from(error.exit_code()).map_or_else(|_| ExitCode::from(1), ExitCode::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_exit_code_maps_variants() {
        let invalid = JShellError::InvalidArguments("bad flag".to_string());
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!("{:?}", jshell_error_exit_code(&invalid))
        );

        let vm_error = JShellError::Vm(ristretto_vm::Error::InternalError("boom".to_string()));
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!("{:?}", jshell_error_exit_code(&vm_error))
        );

        let failed = JShellError::ExecutionFailed { exit_code: 42 };
        assert_eq!(
            format!("{:?}", ExitCode::from(42)),
            format!("{:?}", jshell_error_exit_code(&failed))
        );

        let out_of_range = JShellError::ExecutionFailed { exit_code: -1 };
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!("{:?}", jshell_error_exit_code(&out_of_range))
        );
    }
}
