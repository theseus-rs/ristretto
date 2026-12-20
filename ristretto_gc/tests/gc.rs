#[path = "support/ownership.rs"]
mod ownership;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/adaptive_pacing.rs"]
mod adaptive_pacing;

#[path = "gc/allocation_budget.rs"]
mod allocation_budget;

#[path = "gc/clone_ownership.rs"]
mod clone_ownership;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/collector.rs"]
mod collector;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/concurrent.rs"]
mod concurrent;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/concurrent_verification.rs"]
mod concurrent_verification;

#[path = "gc/contexts.rs"]
mod contexts;

#[path = "gc/cross_heap_ownership.rs"]
mod cross_heap_ownership;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/cycles.rs"]
mod cycles;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/drop_mechanism.rs"]
mod drop_mechanism;

#[path = "gc/edge_identity.rs"]
mod edge_identity;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/error.rs"]
mod error;

#[path = "gc/external_los.rs"]
mod external_los;

#[path = "gc/foreign_guard_ownership.rs"]
mod foreign_guard_ownership;

#[path = "gc/generational.rs"]
mod generational;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/generational_heuristics.rs"]
mod generational_heuristics;

#[path = "gc/immix_core.rs"]
mod immix_core;

#[path = "gc/incremental_tracing.rs"]
mod incremental_tracing;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/integration.rs"]
mod integration;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/latency_instrumentation.rs"]
mod latency_instrumentation;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/memory_leak_regression.rs"]
mod memory_leak_regression;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/memory_safety_regressions.rs"]
mod memory_safety_regressions;

#[path = "gc/nested_cell_ownership.rs"]
mod nested_cell_ownership;

#[path = "gc/old_gen_recycling.rs"]
mod old_gen_recycling;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/old_gen_reuse.rs"]
mod old_gen_reuse;

#[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
#[path = "gc/pause_recorder.rs"]
mod pause_recorder;

#[path = "gc/protocol_models.rs"]
mod protocol_models;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/retention.rs"]
mod retention;

#[cfg(not(target_family = "wasm"))]
#[path = "gc/tracing.rs"]
mod tracing;

#[path = "gc/weak_references.rs"]
mod weak_references;
