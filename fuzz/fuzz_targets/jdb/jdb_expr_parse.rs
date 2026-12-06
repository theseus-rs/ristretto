#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jdb::{parse_assignment, parse_expr};

fuzz_target!(|data: &[u8]| {
    if let Ok(expr) = std::str::from_utf8(data) {
        let _ = parse_expr(expr);
        let _ = parse_assignment(expr);
    }
});
