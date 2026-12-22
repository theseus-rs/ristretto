#[cfg(not(target_family = "wasm"))]
#[path = "integration/cli.rs"]
mod cli;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/compiler.rs"]
mod compiler;

#[cfg(all(not(target_family = "wasm"), feature = "openjdk"))]
#[path = "integration/main_methods.rs"]
mod main_methods;

#[cfg(all(feature = "ristretto", not(target_family = "wasm")))]
#[path = "integration/native_integration.rs"]
mod native_integration;

#[cfg(feature = "openjdk")]
#[path = "integration/vm_api.rs"]
mod vm_api;
