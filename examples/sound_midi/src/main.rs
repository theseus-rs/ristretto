//! Play a standard MIDI file (`entertainer.mid`) from Java using `javax.sound.midi` inside an
//! embedded [`VM`].
//!
//! Enables the `java.desktop` JPMS module so `javax.sound.midi` classes are accessible, then runs
//! the precompiled `PlayMidi` class with the path to `entertainer.mid`. Requires `ristretto_vm`'s
//! `audio` Cargo feature (enabled by default).
//!
//! ```text
//! cargo run -p sound_midi
//! ```

#![forbid(unsafe_code)]

use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::PathBuf;

/// WebAssembly entry point using a single-threaded Tokio runtime.
#[cfg(target_family = "wasm")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    common_main().await
}

/// Native entry point using the default multi-threaded Tokio runtime.
#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn main() -> Result<()> {
    common_main().await
}

/// Creates an embedded JVM with the `java.desktop` module enabled and plays `entertainer.mid` via
/// `PlayMidi`.
async fn common_main() -> Result<()> {
    let cargo_manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let class_path = ClassPath::from(std::slice::from_ref(&cargo_manifest_dir));
    let midi_file = cargo_manifest_dir.join("entertainer.mid");

    // Add the `java.desktop` module because `javax.sound.midi` lives outside `java.base`.
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path)
        .main_class("PlayMidi")
        .add_module("java.desktop")
        .build()?;
    let vm = VM::new(configuration).await?;

    // Pass the MIDI file path as `args[0]` to `PlayMidi.main(String[])`.
    let parameters = [midi_file.to_string_lossy().to_string()];
    let str_params: Vec<&str> = parameters.iter().map(String::as_str).collect();
    let _result = vm.invoke_main(&str_params).await?;
    Ok(())
}
