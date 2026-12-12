#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_intrinsics::native_library::{is_intrinsic_native_library, library_stem, JniVersion};
use ristretto_vm::jni::fuzz::{
    candidate_symbol_names, escape_jni_component, long_symbol_name, short_symbol_name,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let escaped = escape_jni_component(text);
        assert!(escaped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_'));

        let mut parts = text.split('\0');
        let class_name = parts.next().unwrap_or("");
        let method_name = parts.next().unwrap_or("");
        let descriptor = parts.next().unwrap_or("");

        let short = short_symbol_name(class_name, method_name);
        assert!(short.starts_with("Java_"));
        assert!(short
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_'));

        let long = long_symbol_name(class_name, method_name, descriptor);
        assert!(long.starts_with(&short));
        assert!(long[short.len()..].starts_with("__"));
        assert!(long.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));

        let candidates = candidate_symbol_names(class_name, method_name, descriptor);
        assert_eq!(candidates, vec![short, long]);

        let _ = library_stem(text);
        let _ = is_intrinsic_native_library(text);
    }

    if data.len() >= 6 {
        let raw_version = i32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        let java_major = u16::from_le_bytes([data[4], data[5]]);
        let _ = JniVersion::from_i32(raw_version);
        let _ = JniVersion::max_for_java(java_major);
        let _ = JniVersion::is_supported(raw_version, java_major, (data[0] & 1) != 0);
    }
});
