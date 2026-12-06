#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use std::collections::BTreeSet;

use ristretto_jar::{
    derive_automatic_module_identity, is_valid_module_name, module_name_from_bytes,
    parse_module_info_description, Manifest,
};

fuzz_target!(|data: &[u8]| {
    if let Ok(desc) = parse_module_info_description(data, None, &BTreeSet::new()) {
        let _ = desc.format_openjdk();
    }
    let _ = module_name_from_bytes(data);
    if let Ok(name) = std::str::from_utf8(data) {
        let _ = is_valid_module_name(name);
        let _ = derive_automatic_module_identity(None, Some(name));
        let mut manifest = Manifest::new();
        manifest.set_attribute("Automatic-Module-Name", name);
        let _ = derive_automatic_module_identity(Some(&manifest), Some("fuzz-1.0.jar"));
    }
});
