# Ristretto GC

[![Documentation](https://docs.rs/ristretto_gc/badge.svg)](https://docs.rs/ristretto_gc)
[![Code Coverage](https://codecov.io/gh/theseus-rs/ristretto/branch/main/graph/badge.svg)](https://codecov.io/gh/theseus-rs/ristretto)
[![Latest version](https://img.shields.io/crates/v/ristretto_gc.svg)](https://crates.io/crates/ristretto_gc)
[![License](https://img.shields.io/crates/l/ristretto_gc)](https://github.com/theseus-rs/ristretto#license)
[![Semantic Versioning](https://img.shields.io/badge/%E2%9A%99%EF%B8%8F_SemVer-2.0.0-blue)](https://semver.org/spec/v2.0.0.html)

A unified, zero-stop-the-world (zero-STW) **Generational Immix** mark-region garbage collector for the Ristretto JVM.

Native hosts run concurrent background GC workers with asynchronous thread-local handshakes, 64 KiB Immix blocks, 256-byte line-hole recycling, TLAB bump-pointer allocation, and a coalescing Large Object Space (LOS). `wasm32-wasip3`, bare `wasm32-unknown-unknown` / `wasm64-unknown-unknown`, and the browser playground execute the identical collector state machine cooperatively via `step()` without requiring OS threads or shared Wasm memory.

- [Architecture & Invariants](https://github.com/theseus-rs/ristretto/blob/main/ristretto_gc/ARCHITECTURE.md)
- [Performance Benchmarks vs. All OpenJDK 25 GCs & WASM/WASI](https://github.com/theseus-rs/ristretto/blob/main/benchmarks/gc/PERFORMANCE.md)
- [GC Benchmark Suite](https://github.com/theseus-rs/ristretto/blob/main/benchmarks/gc/README.md)

## Features

- **Zero global STW pauses**: Root scanning and SATB draining use asynchronous per-mutator handshakes (`HandshakeCoordinator`) without halting all mutators simultaneously.
- **Generational Immix Arena & LOS**: 64 KiB blocks with 256-byte double-buffered line bitmaps, per-block `mark_bitmap` and `obj_start_bitmap`, lazy `DropList`, and coalescing block-span LOS on a contiguous `mmap` arena (Native Unix) or 64 KiB-aligned slab pool (Wasm / Windows / Miri).
- **Uniform 16-byte `ObjectHeader`**: Shared by flat JVM objects/arrays (`TypeTable`) and Rust host objects (`Gc<T>`, `GlobalRustTypes`).
- **Low-overhead barriers**: Zero read barriers; 512-byte card-table generational write barrier and 1-byte guarded SATB pre-write barrier.
- **Exact Java Reference Semantics**: 5-step `java.lang.ref` processing (`Soft` / `Weak` -> `Final` resurrection -> `Enqueue` -> `Phantom` / `PhantomRetained`) plus `Gc<T>`, `GcRootGuard<T>`, `GcWeak<T>`, `FlatWeak`, and managed `cell::RwLock<T>`.

## Configuration

```rust,no_run
use ristretto_gc::{Configuration, GarbageCollector};

let gc = GarbageCollector::with_config(
    Configuration::builder()
        .max_heap_bytes(512 * 1024 * 1024)
        .allocation_threshold(8 * 1024 * 1024)
        .threads(2)
        .promotion_age(2)
        .full_collection_interval(16)
        .incremental_step_size(1_000)
        .build(),
);
gc.start();
```

### Defaults & Tuning

- `max_heap_bytes`: Defaults to `usize::MAX` (unlimited); set a finite cap to enforce a managed heap limit.
- `threads`: `0` (default) spawns one native background worker; positive values select up to 8 workers. Ignored on WebAssembly where callers advance collection cooperatively.
- `allocation_threshold`: Default 8 MiB (adaptively scaled on smaller bounded heaps).
- `promotion_age`: Default `2` young cycles before block promotion to old generation (minimum `1`).
- `full_collection_interval`: Default `16` young cycles between scheduled full collections (minimum `1`).
- `incremental_step_size`: Default `1_000` work units per incremental step.
- `diagnostics(true)`: Enables allocation-free timing and contention counters via `gc.diagnostics()` (disabled by default).
- `predictive_collection(true)`: Opts in to sampled full-cycle headroom prediction on bounded heaps (disabled by default).
- `Configuration::pause_recorder`: Optional `Arc<PauseRecorder>` field available when the `pause-recorder` feature is enabled (cross-platform via `clock::monotonic_time_ns`).

## Embedding & Root Discipline

- Register an `ExecutionContext` with `gc.register_context()` and run synchronous work inside `context.with(|| ...)` or asynchronous futures inside `context.scope(future).await`. `scope` automatically detaches the mutator across `.await` points so suspended tasks never delay GC handshakes.
- Use `Gc::try_new` / `Gc::try_new_async` for fallible allocation under bounded heaps; when a request cannot be satisfied after recovery, the collector returns `Error::OutOfMemory`.
- Keep Rust locals and values held across suspension alive with `GcRootGuard`, `Gc::clone` (which shares an owning root via `triomphe::Arc`), or `HandleScope`.
- Use managed `cell::RwLock<T>` for interior mutation of traced Rust graphs so write-guard drop publishes card and SATB barriers automatically. Custom `unsafe impl Trace` implementations must visit every outgoing managed edge and forward `TraceOwner` in `attach`/`unroot`.
- Cooperative Wasm embedders invoke `gc.step()` periodically outside managed guards; `gc.collect_full()` and `gc.collect_full_async()` trigger synchronous or asynchronous full collections.
- Call `gc.stop()` during shutdown to join background workers and collect unreachable objects; escaped owning handles remain valid until dropped.

## Cargo Features

| Feature | Description | Default |
|---|---|---|
| `pause-recorder` | Cross-platform preallocated mutator stall & collection-boundary recorder (`PauseRecorder`) | No |

## License

Licensed under either of

* Apache License, Version 2.0, ([LICENSE-APACHE](https://github.com/theseus-rs/ristretto/blob/main/LICENSE-APACHE) or https://www.apache.org/licenses/LICENSE-2.0)
* MIT license ([LICENSE-MIT](https://github.com/theseus-rs/ristretto/blob/main/LICENSE-MIT) or https://opensource.org/licenses/MIT)

at your option.
