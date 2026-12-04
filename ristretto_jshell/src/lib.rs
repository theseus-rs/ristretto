//! # Ristretto `jshell`
//!
//! [![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
//! [![Latest version](https://img.shields.io/crates/v/ristretto_jshell.svg)](https://crates.io/crates/ristretto_jshell)
//! [![License](https://img.shields.io/crates/l/ristretto_jshell)](https://github.com/theseus-rs/ristretto#license)
//! [![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)
//!
//! `ristretto_jshell` provides a Java compliant `jshell` REPL both as a reusable Rust library
//! and as an `OpenJDK`-compatible `jshell` command-line tool. It hosts `OpenJDK`'s
//! `jdk.jshell.tool.JavaShellToolBuilder` directly on [`ristretto_vm::VM`] with in-process local
//! snippet execution (`--execution local`).
//!
//! ## Library Example
//!
//! ```rust,no_run
//! use ristretto_jshell::{FeedbackMode, JShell, JShellError, JShellOptions};
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), JShellError> {
//! let jshell = JShell::default().await?;
//! let options = JShellOptions::new()
//!     .with_feedback(FeedbackMode::Concise)
//!     .with_no_startup(true);
//! let output = jshell.eval_script("1 + 2\n/exit\n", &options).await?;
//! println!("{}", output.stdout);
//! jshell.shutdown().await?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::indexing_slicing,
        reason = "unit tests use direct indexing on verified slices"
    )
)]

mod error;
mod jshell;
mod options;
mod vm_args;

pub use error::JShellError;
pub use jshell::{JShell, JShellOutput};
pub use options::{
    DEFAULT_EXECUTION_SPEC, FeedbackMode, JShellOptions, ensure_default_execution,
    has_execution_option,
};
pub use ristretto_vm::{Configuration, ConfigurationBuilder};
pub use vm_args::{SplitCliArguments, apply_vm_options, split_cli_arguments};
