//! Ristretto `jarsigner` CLI entry point.

#![forbid(unsafe_code)]
// Nightly build-std targets need more depth to resolve the VM thread and frame bounds.
#![recursion_limit = "256"]
#![expect(
    clippy::print_stderr,
    reason = "CLI prints launcher and VM errors to stderr"
)]

mod logging;

use ristretto_jarsigner::{
    ConfigurationBuilder, JarSigner, JarSignerError, apply_vm_options, split_vm_options,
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
    let parsed = match split_vm_options(&raw_arguments) {
        Ok(parsed) => parsed,
        Err(error) => return jarsigner_error_exit_code(&error),
    };

    let mut configuration = ConfigurationBuilder::new();
    // Complex JDK tool paths currently expose JIT state corruption on Windows.
    // Keep the CLI on the interpreter there until the Cranelift ABI boundary is reliable.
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
    configuration = match apply_vm_options(configuration, &parsed.vm_options) {
        Ok(configuration) => configuration,
        Err(error) => return jarsigner_error_exit_code(&error),
    };

    let configuration = match configuration.build() {
        Ok(configuration) => configuration,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };

    let jarsigner = match JarSigner::new(configuration).await {
        Ok(jarsigner) => jarsigner,
        Err(error) => return jarsigner_error_exit_code(&error),
    };

    let result = jarsigner.execute(&parsed.tool_arguments).await;
    if let Err(shutdown_error) = jarsigner.shutdown().await
        && result.is_ok()
    {
        return jarsigner_error_exit_code(&shutdown_error);
    }

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => jarsigner_error_exit_code(&error),
    }
}

fn jarsigner_error_exit_code(error: &JarSignerError) -> ExitCode {
    if matches!(
        error,
        JarSignerError::InvalidVmOption(_)
            | JarSignerError::Vm(_)
            | JarSignerError::UnknownExitCode(_)
    ) {
        eprintln!("{error}");
    }
    u8::try_from(error.exit_code()).map_or_else(|_| ExitCode::from(1), ExitCode::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_jarsigner_error_exit_code() {
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!("{:?}", jarsigner_error_exit_code(&JarSignerError::Failed))
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!(
                "{:?}",
                jarsigner_error_exit_code(&JarSignerError::InvalidVmOption("bad".to_string()))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!(
                "{:?}",
                jarsigner_error_exit_code(&JarSignerError::Vm(ristretto_vm::Error::InternalError(
                    "boom".to_string()
                )))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(4)),
            format!(
                "{:?}",
                jarsigner_error_exit_code(&JarSignerError::StrictWarning(4))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(42)),
            format!(
                "{:?}",
                jarsigner_error_exit_code(&JarSignerError::UnknownExitCode(42))
            )
        );
        assert_eq!(
            format!("{:?}", ExitCode::from(1)),
            format!(
                "{:?}",
                jarsigner_error_exit_code(&JarSignerError::UnknownExitCode(-1))
            )
        );
    }
}
