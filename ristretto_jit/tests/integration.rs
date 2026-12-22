#![cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]

#[path = "integration/fast_compiler.rs"]
mod fast_compiler;

#[path = "integration/wasm_backend.rs"]
mod wasm_backend;
