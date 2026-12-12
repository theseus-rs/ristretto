#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_vm::jni::fuzz::fuzz_reference_handles;

fuzz_target!(|data: &[u8]| {
    assert!(fuzz_reference_handles(data));
});
