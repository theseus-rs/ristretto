#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jmod::{validate_magic, JmodArchive};

fuzz_target!(|data: &[u8]| {
    let _ = validate_magic(data);
    if let Ok(mut archive) = JmodArchive::from_slice(data) {
        let _ = archive.header_version();
        let _ = archive.len();
        let _ = archive.is_empty();
        let _ = archive.entry_names();
        if let Ok(entries) = archive.entries() {
            for entry in entries.iter().take(16) {
                if !entry.is_dir() {
                    let _ = archive.read_entry(entry.full_name());
                }
            }
        }
        if let Ok(output) = archive.describe() {
            let _ = output.to_string();
        }
    }
});
