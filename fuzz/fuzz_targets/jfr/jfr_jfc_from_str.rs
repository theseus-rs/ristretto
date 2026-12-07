#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jfr::Configuration;

fuzz_target!(|data: &[u8]| {
    if let Ok(xml) = std::str::from_utf8(data) {
        if let Ok(mut config) = Configuration::parse_xml(xml) {
            let _ = config.apply_controls();
            let round_trip = config.to_xml();
            let _ = Configuration::parse_xml(&round_trip);
        }
    }
});
