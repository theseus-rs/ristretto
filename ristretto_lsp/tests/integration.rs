#![cfg(not(target_family = "wasm"))]

#[cfg(all(feature = "cli", not(target_family = "wasm")))]
#[path = "integration/cli.rs"]
mod cli;

#[path = "integration/coverage_completion_hover.rs"]
mod coverage_completion_hover;

#[path = "integration/coverage_ide_features.rs"]
mod coverage_ide_features;

#[cfg(all(feature = "cli", not(target_family = "wasm")))]
#[path = "integration/coverage_server_core.rs"]
mod coverage_server_core;

#[path = "integration/lsp_protocol.rs"]
mod lsp_protocol;
