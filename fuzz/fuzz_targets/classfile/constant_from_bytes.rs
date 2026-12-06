#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_classfile::byte_reader::ByteReader;
use ristretto_classfile::Constant;

fuzz_target!(|data: &[u8]| {
    let mut cursor = ByteReader::new(data);
    let _ = Constant::from_bytes(&mut cursor);
});
