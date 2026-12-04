//! Play a PCM WAV audio file (`test.wav`) from Java using `javax.sound.sampled` inside an embedded
//! [`VM`].
//!
//! Enables the `java.desktop` JPMS module so `javax.sound.sampled` classes are accessible, then
//! runs the precompiled `PlayWav` class with the path to `test.wav`. Requires `ristretto_vm`'s
//! `audio` Cargo feature (enabled by default).
//!
//! ```text
//! cargo run -p sound_wav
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

/// Creates an embedded JVM with the `java.desktop` module enabled and plays `test.wav` via
/// `PlayWav`.
async fn common_main() -> Result<()> {
    let cargo_manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let class_path = ClassPath::from(std::slice::from_ref(&cargo_manifest_dir));
    let wav_file = cargo_manifest_dir.join("test.wav");

    // Add the `java.desktop` module because `javax.sound.sampled` lives outside `java.base`.
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path)
        .main_class("PlayWav")
        .add_module("java.desktop")
        .build()?;
    let vm = VM::new(configuration).await?;

    // Pass the WAV file path as `args[0]` to `PlayWav.main(String[])`.
    let parameters = [wav_file.to_string_lossy().to_string()];
    let str_params: Vec<&str> = parameters.iter().map(String::as_str).collect();
    let _result = vm.invoke_main(&str_params).await?;
    Ok(())
}
