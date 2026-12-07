#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_classfile::byte_reader::ByteReader;
use ristretto_classfile::ClassAccessFlags;

fuzz_target!(|data: &[u8]| {
    let mut cursor = ByteReader::new(data);
    let _ = ClassAccessFlags::from_bytes(&mut cursor);
});
