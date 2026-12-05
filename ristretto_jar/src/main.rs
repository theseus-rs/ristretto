//! Ristretto `jar` CLI entry point.

#![forbid(unsafe_code)]

use std::env;
use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let code = ristretto_jar::cli::run(&args, &mut stdin, &mut stdout, &mut stderr);
    ExitCode::from(code)
}
