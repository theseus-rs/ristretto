#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jmod::{validate_module_version, ExcludePattern, ModuleDescription};

fuzz_target!(|data: &[u8]| {
    if let Ok(desc) = ModuleDescription::from_bytes(data) {
        let _ = desc.describe().to_string();
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = validate_module_version(text);
        if text.len() <= 256 {
            let _ = ExcludePattern::parse(text);
        }
    }
});
