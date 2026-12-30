//! Command-line interface for the `ristretto-lsp` native Java Language Server.

use crate::{LspConfig, LspServer, project, transport};
use ristretto_compiler::{CompilerOptions, NativeFileSystem, SourceVersion, TargetVersion};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

const VERSION_TEXT: &str = concat!("ristretto-lsp ", env!("CARGO_PKG_VERSION"));

const HELP_TEXT: &str = "\
Pure-Rust Java Language Server (LSP 3.17) powered by ristretto_compiler

Usage: ristretto-lsp [OPTIONS]

Options:
      --stdio                    Communicate over stdin/stdout (default)
      --tcp <HOST:PORT>          Listen for an LSP client on a TCP address (e.g. 127.0.0.1:9257)
      --java-home <PATH>         Explicit JDK home directory (defaults to $JAVA_HOME or auto-discovered JDK)
      --release <VERSION>        Target Java release/source version (e.g. 8, 11, 17, 21, 25)
  -c, --classpath <PATH>         Additional classpath entries (JARs or directories). Repeatable
      --sourcepath <PATH>        Additional source root directories. Repeatable
      --resolve-dependencies     Allow downloading missing Maven pom.xml dependencies via ristretto_resolver
  -h, --help                     Print help
  -V, --version                  Print version
";

/// Error returned when `ristretto-lsp` command-line arguments are invalid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

/// Outcome of parsing `ristretto-lsp` command-line arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    /// Start the language server with the parsed configuration.
    Run(Cli),
    /// Print CLI usage help and exit successfully.
    Help,
    /// Print CLI version information and exit successfully.
    Version,
}

/// Pure-Rust Java Language Server (LSP 3.17) powered by `ristretto_compiler`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cli {
    /// Communicate over stdin/stdout (default).
    pub stdio: bool,

    /// Listen for an LSP client on a TCP address (e.g. `127.0.0.1:9257`).
    pub tcp: Option<String>,

    /// Explicit JDK home directory (defaults to `$JAVA_HOME` or auto-discovered JDK).
    pub java_home: Option<PathBuf>,

    /// Target Java release/source version (e.g. `8`, `11`, `17`, `21`, `25`).
    pub release: Option<u16>,

    /// Additional classpath entries (JARs or directories). Repeatable.
    pub class_path: Vec<PathBuf>,

    /// Additional source root directories. Repeatable.
    pub source_path: Vec<PathBuf>,

    /// Allow downloading missing Maven `pom.xml` dependencies via `ristretto_resolver`.
    pub resolve_dependencies: bool,
}

impl Cli {
    /// Parses command-line arguments (with the executable name at index 0).
    ///
    /// # Errors
    ///
    /// Returns a [`ParseError`] if an option is unrecognized, missing a required value, has an
    /// invalid `--release` number, contains non-UTF-8 text where UTF-8 is required, or includes
    /// unexpected positional arguments.
    pub fn try_parse_from<I, T>(arguments: I) -> Result<CliAction, ParseError>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let raw: Vec<OsString> = arguments.into_iter().map(Into::into).collect();
        let mut cli = Self::default();
        let mut index = 1;

        while let Some(raw_arg) = raw.get(index) {
            let Some(text) = raw_arg.to_str() else {
                return Err(ParseError::new(format!(
                    "invalid UTF-8 argument '{}'",
                    raw_arg.to_string_lossy()
                )));
            };

            match text {
                "-h" | "--help" => return Ok(CliAction::Help),
                "-V" | "--version" => return Ok(CliAction::Version),
                "--stdio" => {
                    cli.stdio = true;
                    index += 1;
                }
                "--resolve-dependencies" => {
                    cli.resolve_dependencies = true;
                    index += 1;
                }
                "--tcp" => {
                    let value = next_utf8(&raw, index, text)?;
                    cli.tcp = Some(value.to_owned());
                    index += 2;
                }
                "--java-home" => {
                    let value = next_os(&raw, index, text)?;
                    cli.java_home = Some(PathBuf::from(value));
                    index += 2;
                }
                "--release" => {
                    let value = next_utf8(&raw, index, text)?;
                    cli.release = Some(parse_release(value)?);
                    index += 2;
                }
                "-c" | "--classpath" => {
                    let value = next_os(&raw, index, text)?;
                    cli.class_path.push(PathBuf::from(value));
                    index += 2;
                }
                "--sourcepath" => {
                    let value = next_os(&raw, index, text)?;
                    cli.source_path.push(PathBuf::from(value));
                    index += 2;
                }
                _ => {
                    if let Some(value) = text.strip_prefix("--tcp=") {
                        cli.tcp = Some(value.to_owned());
                    } else if let Some(value) = text.strip_prefix("--java-home=") {
                        cli.java_home = Some(PathBuf::from(value));
                    } else if let Some(value) = text.strip_prefix("--release=") {
                        cli.release = Some(parse_release(value)?);
                    } else if let Some(value) = text
                        .strip_prefix("--classpath=")
                        .or_else(|| text.strip_prefix("-c="))
                    {
                        cli.class_path.push(PathBuf::from(value));
                    } else if let Some(value) = text.strip_prefix("-c")
                        && !value.is_empty()
                    {
                        cli.class_path.push(PathBuf::from(value));
                    } else if let Some(value) = text.strip_prefix("--sourcepath=") {
                        cli.source_path.push(PathBuf::from(value));
                    } else if text.starts_with('-') {
                        return Err(ParseError::new(format!("unexpected argument '{text}'")));
                    } else {
                        return Err(ParseError::new(format!(
                            "unexpected positional argument '{text}'"
                        )));
                    }
                    index += 1;
                }
            }
        }

        Ok(CliAction::Run(cli))
    }
}

fn next_os<'a>(raw: &'a [OsString], index: usize, flag: &str) -> Result<&'a OsStr, ParseError> {
    raw.get(index + 1)
        .map(OsString::as_os_str)
        .ok_or_else(|| ParseError::new(format!("a value is required for '{flag}'")))
}

fn next_utf8<'a>(raw: &'a [OsString], index: usize, flag: &str) -> Result<&'a str, ParseError> {
    let value = next_os(raw, index, flag)?;
    value.to_str().ok_or_else(|| {
        ParseError::new(format!(
            "invalid UTF-8 value for '{flag}': '{}'",
            value.to_string_lossy()
        ))
    })
}

fn parse_release(value: &str) -> Result<u16, ParseError> {
    value.parse::<u16>().map_err(|_| {
        ParseError::new(format!(
            "invalid value '{value}' for '--release': expected an integer"
        ))
    })
}

/// Parses command-line arguments and runs the `ristretto-lsp` server until exit.
pub fn run() -> ExitCode {
    let cli = match Cli::try_parse_from(env::args_os()) {
        Ok(CliAction::Run(cli)) => cli,
        Ok(CliAction::Help) => {
            let _ = io::stdout().lock().write_all(HELP_TEXT.as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::Version) => {
            let _ = writeln!(io::stdout().lock(), "{VERSION_TEXT}");
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(
                stderr,
                "error: {err}\n\nFor more information, try '--help'."
            );
            return ExitCode::from(2);
        }
    };

    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(EnvFilter::from_default_env())
        .with_ansi(false)
        .init();

    let config = LspConfig {
        java_home: cli.java_home.clone(),
        java_version: cli.release,
        class_path: cli.class_path.clone(),
        source_path: cli.source_path.clone(),
        resolve_dependencies: cli.resolve_dependencies,
        in_memory_only: false,
        inspections: None,
    };

    let mut options = CompilerOptions {
        java_home: cli.java_home,
        class_path: cli.class_path,
        source_path: cli.source_path,
        ..CompilerOptions::default()
    };
    if let Some(release) = cli.release
        && let Some(sv) = SourceVersion::from_major(release)
    {
        options.source_version = sv;
        options.target_version = TargetVersion(sv);
    }

    let vfs = Arc::new(NativeFileSystem);
    let mut server = match LspServer::new(options, vfs, config) {
        Ok(s) => s.with_project_discovery(Box::new(project::discover_workspace)),
        Err(err) => {
            tracing::error!("Failed to start ristretto-lsp: {err}");
            return ExitCode::FAILURE;
        }
    };

    let result = if let Some(addr) = cli.tcp.as_deref() {
        transport::serve_tcp(addr, &mut server)
    } else {
        transport::serve_stdio(&mut server)
    };

    match result {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(u8::try_from(code.clamp(1, 255)).unwrap_or(1)),
        Err(err) => {
            tracing::error!("ristretto-lsp terminated with error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_defaults_and_help_and_version() {
        assert_eq!(
            Cli::try_parse_from(["ristretto-lsp"]),
            Ok(CliAction::Run(Cli::default()))
        );
        assert_eq!(
            Cli::try_parse_from(["ristretto-lsp", "-h"]),
            Ok(CliAction::Help)
        );
        assert_eq!(
            Cli::try_parse_from(["ristretto-lsp", "--help"]),
            Ok(CliAction::Help)
        );
        assert_eq!(
            Cli::try_parse_from(["ristretto-lsp", "-V"]),
            Ok(CliAction::Version)
        );
        assert_eq!(
            Cli::try_parse_from(["ristretto-lsp", "--version"]),
            Ok(CliAction::Version)
        );
    }

    #[test]
    fn parse_all_flags_separate_and_inline() {
        let separate = Cli::try_parse_from([
            "ristretto-lsp",
            "--stdio",
            "--tcp",
            "127.0.0.1:9257",
            "--java-home",
            "/jdk",
            "--release",
            "21",
            "-c",
            "a.jar",
            "--classpath",
            "b.jar",
            "--sourcepath",
            "src",
            "--resolve-dependencies",
        ])
        .expect("separate args");
        assert_eq!(
            separate,
            CliAction::Run(Cli {
                stdio: true,
                tcp: Some("127.0.0.1:9257".to_owned()),
                java_home: Some(PathBuf::from("/jdk")),
                release: Some(21),
                class_path: vec![PathBuf::from("a.jar"), PathBuf::from("b.jar")],
                source_path: vec![PathBuf::from("src")],
                resolve_dependencies: true,
            })
        );

        let inline = Cli::try_parse_from([
            "ristretto-lsp",
            "--tcp=127.0.0.1:9999",
            "--java-home=/jdk25",
            "--release=25",
            "-c=c1.jar",
            "-cc2.jar",
            "--classpath=c3.jar",
            "--sourcepath=src/main/java",
        ])
        .expect("inline args");
        assert_eq!(
            inline,
            CliAction::Run(Cli {
                stdio: false,
                tcp: Some("127.0.0.1:9999".to_owned()),
                java_home: Some(PathBuf::from("/jdk25")),
                release: Some(25),
                class_path: vec![
                    PathBuf::from("c1.jar"),
                    PathBuf::from("c2.jar"),
                    PathBuf::from("c3.jar"),
                ],
                source_path: vec![PathBuf::from("src/main/java")],
                resolve_dependencies: false,
            })
        );
    }

    #[test]
    fn parse_errors_for_invalid_flags_values_and_positionals() {
        for argv in [
            vec!["ristretto-lsp", "--unknown"],
            vec!["ristretto-lsp", "extra"],
            vec!["ristretto-lsp", "--tcp"],
            vec!["ristretto-lsp", "--java-home"],
            vec!["ristretto-lsp", "--release"],
            vec!["ristretto-lsp", "--release", "abc"],
            vec!["ristretto-lsp", "--release=999999"],
            vec!["ristretto-lsp", "-c"],
            vec!["ristretto-lsp", "--classpath"],
            vec!["ristretto-lsp", "--sourcepath"],
        ] {
            let err = Cli::try_parse_from(argv.clone())
                .expect_err(&format!("expected failure for {argv:?}"));
            assert_ne!(err.to_string(), "");
        }

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let bad_flag = vec![
                OsString::from("ristretto-lsp"),
                OsString::from_vec(vec![b'-', 0xFF]),
            ];
            assert!(Cli::try_parse_from(bad_flag).is_err());

            let bad_tcp = vec![
                OsString::from("ristretto-lsp"),
                OsString::from("--tcp"),
                OsString::from_vec(vec![0xFF]),
            ];
            assert!(Cli::try_parse_from(bad_tcp).is_err());
        }
    }
}
