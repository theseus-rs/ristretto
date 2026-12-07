#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jimage::Image;

fuzz_target!(|data: &[u8]| {
    if let Ok(image) = Image::from_bytes(data.to_vec()) {
        let _ = image.info();
        let _ = image.module_names();
        let _ = image.get_resource("/java.base/java/lang/Object.class");
        if let Ok(entries) = image.list_entries() {
            for entry in entries.iter().take(64) {
                let _ = image.get_resource(entry.full_name());
            }
            if entries.len() <= 64 {
                let _ = image.verify(None);
            }
        }
        for resource in image.iter().take(64) {
            let _ = resource;
        }
    }
});
