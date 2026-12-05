//! Ristretto `jdb` CLI entry point.

#![forbid(unsafe_code)]

use std::env;
use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let code = ristretto_jdb::cli::run(&args, stdin, &mut stdout, &mut stderr);
    ExitCode::from(code)
}
