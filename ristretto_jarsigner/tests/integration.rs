#![cfg(not(target_family = "wasm"))]

#[cfg(all(feature = "cli", not(target_family = "wasm")))]
#[path = "integration/cli.rs"]
mod cli;

#[path = "integration/jarsigner.rs"]
mod jarsigner;
