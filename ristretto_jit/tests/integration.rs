#![cfg(all(
    not(target_family = "wasm"),
    any(
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    )
))]

#[path = "integration/fast_compiler.rs"]
mod fast_compiler;

#[cfg(target_endian = "little")]
#[path = "integration/wasm_backend.rs"]
mod wasm_backend;
