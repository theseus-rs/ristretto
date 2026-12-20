#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_compiler::CompilerOptions;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if text.len() > 8 * 1024 {
        return;
    }
    let args: Vec<&str> = text.split('\0').take(64).collect();
    let _ = CompilerOptions::parse_javac_args(&args);
});
