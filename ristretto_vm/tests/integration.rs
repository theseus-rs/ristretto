#[cfg(not(target_family = "wasm"))]
#[path = "integration/compiler.rs"]
mod compiler;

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

#[cfg(not(target_family = "wasm"))]
#[path = "integration/main_methods.rs"]
mod main_methods;
