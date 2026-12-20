#[path = "integration/atomic_primitive_arrays.rs"]
mod atomic_primitive_arrays;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/class_loader.rs"]
mod class_loader;

#[path = "integration/default_projection_progress.rs"]
mod default_projection_progress;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/jimage.rs"]
mod jimage;

#[path = "integration/module.rs"]
mod module;

#[path = "integration/rooted_array_projection.rs"]
mod rooted_array_projection;

#[cfg(not(target_family = "wasm"))]
#[path = "integration/runtime.rs"]
mod runtime;
