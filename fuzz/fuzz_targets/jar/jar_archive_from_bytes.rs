#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use std::path::Path;

use ristretto_jar::{
    describe_module_bytes, generate_index_bytes, is_valid_jar_entry_name, list_jar_bytes,
    safe_extract_path, validate_jar_bytes,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(entries) = list_jar_bytes(data) {
        let root = Path::new("/tmp/ristretto-fuzz-jar");
        for entry in entries.iter().take(64) {
            let _ = entry.format_verbose();
            let _ = is_valid_jar_entry_name(&entry.name);
            let _ = safe_extract_path(root, &entry.name);
        }
    }
    let _ = validate_jar_bytes(data);
    if let Ok(desc) = describe_module_bytes(data, None, Some("fuzz-1.0.jar"), None) {
        let _ = desc.format_openjdk();
    }
    let _ = generate_index_bytes("fuzz.jar", data, &[]);
});
