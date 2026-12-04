//! Ristretto `jshell` CLI entry point.

#![forbid(unsafe_code)]
#![expect(clippy::print_stderr, reason = "CLI prints jshell errors to stderr")]

mod logging;

use ristretto_jshell::{
    ConfigurationBuilder, JShell, JShellError, apply_vm_options, split_cli_arguments,
};
use std::env;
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
    let split = match split_cli_arguments(&raw_arguments) {
        Ok(split) => split,
        Err(error) => return jshell_error_exit_code(&error),
    };

    let mut configuration = ConfigurationBuilder::new();
    // JShell compiles every snippet with javac; keep Windows on the interpreter until the
    // Cranelift ABI boundary handles javac's complex diagnostic paths reliably.
    if cfg!(target_os = "windows") {
        configuration = configuration.interpreted(true);
    }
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
