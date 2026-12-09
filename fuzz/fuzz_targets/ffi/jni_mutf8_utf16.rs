#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_vm::jni::fuzz::{decode_mutf8_to_utf16, encode_utf16_to_mutf8, mutf8_byte_len};

fuzz_target!(|data: &[u8]| {
    // 1. Decode arbitrary untrusted bytes as Modified UTF-8 -> UTF-16 -> re-encode -> verify invariants.
    let decoded = decode_mutf8_to_utf16(data);
    let encoded = encode_utf16_to_mutf8(&decoded, false);
    assert_eq!(encoded.len(), mutf8_byte_len(&decoded));
    assert!(!encoded.contains(&0));
    assert_eq!(decode_mutf8_to_utf16(&encoded), decoded);

    let encoded_nul = encode_utf16_to_mutf8(&decoded, true);
    assert_eq!(encoded_nul.len(), encoded.len() + 1);
    assert_eq!(encoded_nul.last(), Some(&0));

    // 2. Treat raw bytes as arbitrary UTF-16 code units (including lone surrogates and U+0000)
    // and verify lossless round-trip through Modified UTF-8.
    let utf16: Vec<u16> = data
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    let round_encoded = encode_utf16_to_mutf8(&utf16, false);
    assert_eq!(round_encoded.len(), mutf8_byte_len(&utf16));
    assert!(!round_encoded.contains(&0));
    assert_eq!(decode_mutf8_to_utf16(&round_encoded), utf16);
});
