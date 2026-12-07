#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_classfile::attributes::Record;
use ristretto_classfile::byte_reader::ByteReader;
use ristretto_classfile::ConstantPool;

fuzz_target!(|data: &[u8]| {
    let mut cursor = ByteReader::new(data);
    let constant_pool = ConstantPool::default();
    let _ = Record::from_bytes(&constant_pool, &mut cursor);
});
