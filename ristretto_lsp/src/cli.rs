//! Command-line interface for the `ristretto-lsp` native Java Language Server.

use crate::{LspConfig, LspServer, project, transport};
use clap::Parser;
use ristretto_compiler::{CompilerOptions, NativeFileSystem, SourceVersion, TargetVersion};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

/// Pure-Rust Java Language Server (LSP 3.17) powered by `ristretto_compiler`.
#[derive(Debug, Parser)]
#[command(name = "ristretto-lsp", version, about)]
pub struct Cli {
    /// Communicate over stdin/stdout (default).
    #[arg(long, default_value_t = false)]
    pub stdio: bool,

    /// Listen for an LSP client on a TCP address (e.g. `127.0.0.1:9257`).
    #[arg(long, value_name = "HOST:PORT")]
    pub tcp: Option<String>,

    /// Explicit JDK home directory (defaults to `$JAVA_HOME` or auto-discovered JDK).
    #[arg(long, value_name = "PATH")]
    pub java_home: Option<PathBuf>,

    /// Target Java release/source version (e.g. `8`, `11`, `17`, `21`, `25`).
    #[arg(long, value_name = "VERSION")]
    pub release: Option<u16>,

    /// Additional classpath entries (JARs or directories). Repeatable.
    #[arg(short = 'c', long = "classpath", value_name = "PATH")]
    pub class_path: Vec<PathBuf>,

    /// Additional source root directories. Repeatable.
    #[arg(long = "sourcepath", value_name = "PATH")]
    pub source_path: Vec<PathBuf>,

    /// Allow downloading missing Maven `pom.xml` dependencies via `ristretto_resolver`.
    #[arg(long, default_value_t = false)]
    pub resolve_dependencies: bool,
}

/// Parses command-line arguments and runs the `ristretto-lsp` server until exit.
pub fn run() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::from_default_env())
        .with_ansi(false)
        .init();

    let cli = Cli::parse();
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
