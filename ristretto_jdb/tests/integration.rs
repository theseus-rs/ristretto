#![cfg(not(target_family = "wasm"))]
#![forbid(unsafe_code)]

#[cfg(all(feature = "cli", not(target_family = "wasm")))]
#[path = "integration/cli.rs"]
mod cli;

#[path = "integration/client.rs"]
mod client;
