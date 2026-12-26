#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

fuzz_target!(|data: &[u8]| {
    let _ = ristretto_vm::validate_cds_archive_bytes(data);
});
