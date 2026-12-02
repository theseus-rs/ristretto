#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_admission.rs"]
mod canonical_admission;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_arrays.rs"]
mod canonical_arrays;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_call_boundary.rs"]
mod canonical_call_boundary;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_cast.rs"]
mod canonical_cast;

#[cfg(all(feature = "experimental-canonical-jit", not(target_family = "wasm")))]
#[path = "integration/canonical_compiled.rs"]
mod canonical_compiled;

#[cfg(all(feature = "experimental-canonical-jit", not(target_family = "wasm")))]
#[path = "integration/canonical_compiled_scalars.rs"]
mod canonical_compiled_scalars;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_heap.rs"]
mod canonical_heap;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_initialization.rs"]
mod canonical_initialization;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_initialization_faults.rs"]
mod canonical_initialization_faults;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_java.rs"]
mod canonical_java;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_objects.rs"]
mod canonical_objects;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_reference_arrays.rs"]
mod canonical_reference_arrays;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_ring.rs"]
mod canonical_ring;

#[cfg(feature = "experimental-canonical-runtime")]
#[path = "integration/canonical_statics.rs"]
mod canonical_statics;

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
