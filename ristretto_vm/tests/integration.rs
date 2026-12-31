#![recursion_limit = "256"]

#[cfg(not(target_family = "wasm"))]
mod common;

#[path = "integration/enumeration.rs"]
mod enumeration;

#[path = "integration/gc.rs"]
mod gc;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/gc_memory_leak.rs"]
mod gc_memory_leak;

#[path = "integration/hello_world.rs"]
mod hello_world;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/jdbc_h2.rs"]
mod jdbc_h2;

#[path = "integration/stdio_file_descriptor.rs"]
mod stdio_file_descriptor;

#[path = "integration/allocation_cooperation.rs"]
mod allocation_cooperation;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/attach_api.rs"]
mod attach_api;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/cds_archive.rs"]
mod cds_archive;
#[cfg(any(
    all(
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ),
        target_endian = "little",
        not(any(target_os = "dragonfly", target_os = "solaris"))
    ),
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
#[path = "integration/fast_jit.rs"]
mod fast_jit;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/gc_references.rs"]
mod gc_references;
#[cfg(target_os = "wasi")]
#[path = "integration/gc_wasi.rs"]
mod gc_wasi;
#[cfg(all(not(target_family = "wasm"), feature = "gui-core"))]
#[path = "integration/gui.rs"]
mod gui;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/headless_graphics.rs"]
mod headless_graphics;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/jdwp_jvmti.rs"]
mod jdwp_jvmti;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/jfr.rs"]
mod jfr;
#[cfg(any(
    all(
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ),
        target_endian = "little",
        not(any(target_os = "dragonfly", target_os = "solaris"))
    ),
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
#[path = "integration/jit_gc_stress.rs"]
mod jit_gc_stress;
#[path = "integration/monitors.rs"]
mod monitors;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/reg_vm.rs"]
mod reg_vm;
#[cfg(not(target_family = "wasm"))]
#[path = "integration/security_manager.rs"]
mod security_manager;
#[cfg(any(
    all(
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ),
        target_endian = "little",
        not(any(target_os = "dragonfly", target_os = "solaris"))
    ),
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
#[path = "integration/tier2_jit.rs"]
mod tier2_jit;
#[cfg(any(
    all(
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ),
        target_endian = "little",
        not(any(
            target_os = "dragonfly",
            target_os = "solaris",
            all(target_os = "windows", target_arch = "aarch64")
        ))
    ),
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
#[path = "integration/vector_api.rs"]
mod vector_api;
// Preopens the host's JDK `lib/modules` into a `wasm32-wasip3` (Linux/WASI) guest, so only
// Linux hosts supply a compatible Linux JDK image (macOS and Windows JDKs depend on host-only
// native dispatchers such as `MacOSXNativeDispatcher` / `Win32ErrorMode`).
#[cfg(all(
    target_os = "linux",
    target_endian = "little",
    target_pointer_width = "64"
))]
#[path = "integration/wasm_jit.rs"]
mod wasm_jit;
