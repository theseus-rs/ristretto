//! `ristretto-lsp` native Java Language Server CLI.

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    ristretto_lsp::cli::run()
}
