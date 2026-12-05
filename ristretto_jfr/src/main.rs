//! Entry point for the `jfr` command-line tool.

#![forbid(unsafe_code)]

use std::io::{self, BufReader};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stdin = BufReader::new(io::stdin());
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    let code = ristretto_jfr::cli::run(&args, stdin, &mut stdout, &mut stderr);
    ExitCode::from(code)
}
