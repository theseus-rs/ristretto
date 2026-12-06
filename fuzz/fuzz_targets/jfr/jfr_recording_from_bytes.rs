#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_jfr::{format_metadata, scrub_bytes, summarize, EventFilter, Recording, ScrubFilter};

fuzz_target!(|data: &[u8]| {
    if let Ok(recording) = Recording::from_bytes(data) {
        let _ = recording.events();
        let _ = summarize(&recording);
        if let Some(metadata) = recording.metadata() {
            let _ = format_metadata(metadata, &EventFilter::default());
        }
        let _ = scrub_bytes(data, &ScrubFilter::default());
    }
});
