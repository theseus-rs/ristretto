#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use std::ffi::OsString;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let args: Vec<OsString> = text.split_whitespace().map(OsString::from).collect();
        let _ = ristretto_jarsigner::split_vm_options(&args);
    }
});
