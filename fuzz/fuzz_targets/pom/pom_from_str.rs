#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use ristretto_pom::{PomVersion, Project};

fuzz_target!(|data: &[u8]| {
    if let Ok(project) = Project::from_reader(data) {
        let mut out = Vec::new();
        if project.to_writer(&mut out).is_ok() {
            let _ = Project::from_reader(out.as_slice());
        }
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = text.parse::<PomVersion>();
    }
});
