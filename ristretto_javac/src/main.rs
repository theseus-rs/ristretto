//! Ristretto `javac` CLI entry point.

#![forbid(unsafe_code)]
// Nightly build-std targets need more depth to resolve Tokio's shutdown task.
#![recursion_limit = "256"]
#![expect(clippy::print_stderr, reason = "CLI prints compiler errors to stderr")]
#![cfg_attr(
    feature = "ristretto",
    expect(
        clippy::print_stdout,
        reason = "CLI prints --explain diagnostic output to stdout"
    )
)]

mod logging;

#[cfg(all(
    feature = "mimalloc",
    not(miri),
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        all(target_os = "windows", target_env = "msvc"),
        target_os = "macos",
        all(target_os = "linux", any(target_env = "gnu", target_env = "musl"))
    )
))]
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(feature = "ristretto")]
use ristretto_javac::{ColorMode, DiagnosticCode, ErrorFormat, try_compile_cli_sync};
use ristretto_javac::{Compiler, CompilerBackend, Error};
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;
use std::str::FromStr;

#[cfg(not(feature = "ristretto"))]
fn parse_openjdk_error_format(value: &str) -> Result<(), String> {
    match value.to_ascii_lowercase().as_str() {
        "classic" => Ok(()),
        "annotated" => Err(
            "error format 'annotated' requires the `ristretto` compiler backend feature"
                .to_string(),
        ),
        other => Err(format!(
            "unknown error format '{other}' (expected 'classic' or 'annotated')"
        )),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "CLI argument parsing and fast-path dispatch are clearest in a single entry point"
)]
fn main() -> ExitCode {
    let mut explicit_backend = None;
    let mut explicit_error_format = None;

    #[cfg(feature = "ristretto")]
    let mut explicit_color_mode: Option<ColorMode> = None;

    let raw_args: Vec<OsString> = env::args_os().skip(1).collect();
    let mut forwarded_args: Vec<OsString> = Vec::with_capacity(raw_args.len());
    let mut i = 0usize;
    while i < raw_args.len() {
        let Some(arg) = raw_args.get(i) else {
            break;
        };
        let lossy = arg.to_string_lossy();
        if let Some(val) = lossy.strip_prefix("--backend=") {
            match CompilerBackend::from_str(val) {
                Ok(b) => explicit_backend = Some(b),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
        } else if lossy == "--backend" {
            i += 1;
            let Some(val) = raw_args.get(i) else {
                eprintln!("error: --backend requires an argument ('ristretto' or 'openjdk')");
                return ExitCode::from(2);
            };
            match CompilerBackend::from_str(&val.to_string_lossy()) {
                Ok(b) => explicit_backend = Some(b),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
        } else if lossy == "--error-format" || lossy.starts_with("--error-format=") {
            let value = if let Some(val) = lossy.strip_prefix("--error-format=") {
                std::borrow::Cow::Borrowed(val)
            } else {
                i += 1;
                let Some(val) = raw_args.get(i) else {
                    eprintln!(
                        "error: --error-format requires an argument ('classic' or 'annotated')"
                    );
                    return ExitCode::from(2);
                };
                val.to_string_lossy()
            };
            #[cfg(feature = "ristretto")]
            let parsed = ErrorFormat::from_str(&value);
            #[cfg(not(feature = "ristretto"))]
            let parsed = parse_openjdk_error_format(&value);
            match parsed {
                Ok(f) => explicit_error_format = Some(f),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
        } else if let Some(val) = lossy.strip_prefix("--color=") {
            #[cfg(feature = "ristretto")]
            match ColorMode::from_str(val) {
                Ok(c) => explicit_color_mode = Some(c),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
            #[cfg(not(feature = "ristretto"))]
            {
                let _ = val;
                eprintln!("error: --color requires the `ristretto` compiler backend feature");
                return ExitCode::from(2);
            }
        } else if lossy == "--color" {
            i += 1;
            let Some(val) = raw_args.get(i) else {
                eprintln!("error: --color requires an argument ('auto', 'always', or 'never')");
                return ExitCode::from(2);
            };
            #[cfg(feature = "ristretto")]
            match ColorMode::from_str(&val.to_string_lossy()) {
                Ok(c) => explicit_color_mode = Some(c),
                Err(msg) => {
                    eprintln!("error: {msg}");
                    return ExitCode::from(2);
                }
            }
            #[cfg(not(feature = "ristretto"))]
            {
                let _ = val;
                eprintln!("error: --color requires the `ristretto` compiler backend feature");
                return ExitCode::from(2);
            }
        } else if let Some(val) = lossy.strip_prefix("--explain=") {
            #[cfg(feature = "ristretto")]
            {
                if let Some(code) = DiagnosticCode::from_str_code(val) {
                    println!("{}", code.explain());
                    return ExitCode::SUCCESS;
                }
                let codes: Vec<&str> = DiagnosticCode::ALL.iter().map(|c| c.0).collect();
                eprintln!(
                    "error: unknown diagnostic code '{val}' (available: {})",
                    codes.join(", ")
                );
                return ExitCode::from(2);
            }
            #[cfg(not(feature = "ristretto"))]
            {
                let _ = val;
                eprintln!("error: --explain requires the `ristretto` compiler backend feature");
                return ExitCode::from(2);
            }
        } else if lossy == "--explain" {
            i += 1;
            let Some(val) = raw_args.get(i) else {
                eprintln!("error: --explain requires a diagnostic code (e.g., J0200)");
                return ExitCode::from(2);
            };
            let code_str = val.to_string_lossy();
            #[cfg(feature = "ristretto")]
            {
                if let Some(code) = DiagnosticCode::from_str_code(&code_str) {
                    println!("{}", code.explain());
                    return ExitCode::SUCCESS;
                }
                let codes: Vec<&str> = DiagnosticCode::ALL.iter().map(|c| c.0).collect();
                eprintln!(
                    "error: unknown diagnostic code '{code_str}' (available: {})",
                    codes.join(", ")
                );
                return ExitCode::from(2);
            }
            #[cfg(not(feature = "ristretto"))]
            {
                let _ = code_str;
                eprintln!("error: --explain requires the `ristretto` compiler backend feature");
                return ExitCode::from(2);
            }
        } else {
            forwarded_args.push(arg.clone());
        }
        i += 1;
    }

    let backend = if let Some(backend) = explicit_backend {
        backend
    } else if let Ok(val) = env::var("RISTRETTO_JAVAC_BACKEND")
        && !val.trim().is_empty()
    {
        match CompilerBackend::from_str(val.trim()) {
            Ok(b) => b,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(2);
            }
        }
    } else {
        CompilerBackend::default()
    };

    #[cfg(feature = "ristretto")]
    let error_format = if let Some(format) = explicit_error_format {
        format
    } else if let Ok(val) = env::var("RISTRETTO_ERROR_FORMAT")
        && !val.trim().is_empty()
    {
        match ErrorFormat::from_str(val.trim()) {
            Ok(format) => format,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(2);
            }
        }
    } else {
        ErrorFormat::Classic
    };
    #[cfg(not(feature = "ristretto"))]
    if explicit_error_format.is_none()
        && let Ok(val) = env::var("RISTRETTO_ERROR_FORMAT")
        && !val.trim().is_empty()
        && let Err(msg) = parse_openjdk_error_format(val.trim())
    {
        eprintln!("error: {msg}");
        return ExitCode::from(2);
    }
    let java_version = env::var("JAVA_VERSION").ok();
    let class_path = env::var_os("CLASSPATH").map(|s| s.to_string_lossy().into_owned());

    #[cfg(feature = "ristretto")]
    let color_mode = explicit_color_mode.unwrap_or(match error_format {
        ErrorFormat::Annotated => ColorMode::Auto,
        ErrorFormat::Classic => ColorMode::Never,
    });

    // Zero-overhead synchronous fast path for the pure-Rust Ristretto backend:
    // skips Tokio thread-pool startup and tracing initialization when a local JDK is present.
    #[cfg(feature = "ristretto")]
    if backend == CompilerBackend::Ristretto
        && env::var_os("RISTRETTO_LOG").is_none()
        && let Some(result) = try_compile_cli_sync(
            &forwarded_args,
            java_version.as_deref(),
            class_path.as_deref(),
            error_format,
            color_mode,
        )
    {
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => compiler_error_exit_code(&error),
        };
    }

    let runtime = {
        #[cfg(any(
            target_family = "wasm",
            target_endian = "big",
            target_os = "dragonfly",
            target_arch = "mips",
            target_arch = "mips64"
        ))]
        {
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
        {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
        }
    };
    let runtime = match runtime {
        Ok(rt) => rt,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(3);
        }
    };
    runtime.block_on(common_main(
        backend,
        #[cfg(feature = "ristretto")]
        error_format,
        #[cfg(feature = "ristretto")]
        color_mode,
        java_version,
        class_path,
        forwarded_args,
    ))
}

async fn common_main(
    backend: CompilerBackend,
    #[cfg(feature = "ristretto")] error_format: ErrorFormat,
    #[cfg(feature = "ristretto")] color_mode: ColorMode,
    java_version: Option<String>,
    class_path: Option<String>,
    forwarded_args: Vec<OsString>,
) -> ExitCode {
    if let Err(error) = logging::initialize() {
        eprintln!("{error}");
        return ExitCode::from(3);
    }

    let mut builder = Compiler::builder().backend(backend);
    #[cfg(feature = "ristretto")]
    {
        builder = builder.error_format(error_format).color_mode(color_mode);
    }
    if let Some(java_version) = java_version {
        builder = builder.java_version(java_version);
    }
    if let Some(class_path) = class_path {
        builder = builder.add_system_property("env.class.path", class_path);
    }
    let compiler = match builder.build().await {
        Ok(compiler) => compiler,
        Err(error) => return compiler_error_exit_code(&error),
    };
    let result = compiler.compile(&forwarded_args).await;
    let shutdown = compiler.shutdown().await;
    match result {
        Ok(()) => match shutdown {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => compiler_error_exit_code(&error),
        },
        Err(error) => compiler_error_exit_code(&error),
    }
}

fn compiler_error_exit_code(error: &Error) -> ExitCode {
    let print_error = matches!(
        error,
        Error::ClassLoader(_) | Error::InternalError(_) | Error::UnknownExitCode(_)
    );
    #[cfg(feature = "openjdk")]
    let print_error = print_error || matches!(error, Error::Vm(_));
    if print_error {
        eprintln!("{error}");
    }
    u8::try_from(error.exit_code()).map_or_else(|_| ExitCode::from(3), ExitCode::from)
}
