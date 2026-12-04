//! Ristretto `javac` CLI entry point.

#![forbid(unsafe_code)]
#![expect(clippy::print_stderr, reason = "CLI prints compiler errors to stderr")]

mod logging;

use ristretto_javac::{Compiler, Error};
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
        return ExitCode::from(3);
    }

    let mut builder = Compiler::builder();
    // Javac's complex diagnostic paths currently expose JIT state corruption on Windows. Keep
    // the CLI on the interpreter there until the Cranelift ABI boundary is reliable.
    if cfg!(target_os = "windows") {
        builder = builder.interpreted(true);
    }
    if let Ok(java_version) = env::var("JAVA_VERSION") {
        builder = builder.java_version(java_version);
    }
    if let Some(class_path) = env::var_os("CLASSPATH") {
        builder = builder.add_system_property("env.class.path", class_path.to_string_lossy());
    }
    let compiler = match builder.build().await {
        Ok(compiler) => compiler,
        Err(error) => return compiler_error_exit_code(&error),
    };
    let arguments = env::args_os().skip(1).collect::<Vec<_>>();
    match compiler.compile(&arguments).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => compiler_error_exit_code(&error),
    }
}

fn compiler_error_exit_code(error: &Error) -> ExitCode {
    if matches!(error, Error::Vm(_) | Error::UnknownExitCode(_)) {
        eprintln!("{error}");
    }
    u8::try_from(error.exit_code()).map_or_else(|_| ExitCode::from(3), ExitCode::from)
}
