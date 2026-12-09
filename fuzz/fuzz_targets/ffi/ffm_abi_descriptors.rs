#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_intrinsics::jdk::internal::foreign::abi::fuzz::fuzz_abi_descriptors;

fuzz_target!(|data: &[u8]| {
    assert!(fuzz_abi_descriptors(data));
});
