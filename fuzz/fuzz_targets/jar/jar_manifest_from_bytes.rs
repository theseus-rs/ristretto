#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jar::Manifest;

fuzz_target!(|data: &[u8]| {
    if let Ok(manifest) = Manifest::from_bytes(data) {
        let _ = manifest.is_multi_release();
        let _ = manifest.main_class();
        let _ = manifest.automatic_module_name();
        let _ = manifest.class_path();

        let serialized = manifest.to_bytes();
        let _ = Manifest::from_bytes(&serialized);

        let mut merged = Manifest::default_jar();
        merged.merge(&manifest);
        let _ = merged.to_manifest_string();
    }
});
