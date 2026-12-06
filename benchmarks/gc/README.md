# Ristretto GC Benchmark Suite

End-to-end GC comparison harness executing identical Java 8 bytecode ([GcBench.java](GcBench.java)) across Ristretto (native JIT, native interpreted, and `wasm32-wasip3` / Wasmtime) and all six reclaiming HotSpot OpenJDK 25 GC implementations (`serial`, `parallel`, `g1`, `zgc`, `shenandoah`, `shenandoah-gen`).

- [Documented Performance Statistics, Tables & SVG Graphs](PERFORMANCE.md)
- [Ristretto GC Architecture](../../ristretto_gc/ARCHITECTURE.md)

## Workloads

All allocation workloads escape into a static root array, validate element integrity on every operation, and run a post-measurement full-retention audit plus exact checksum verification in `report.py`:

| Workload | Operation | What It Exercises |
|---|---|---|
| `control` | Volatile scalar publication with no workload allocation | Timer/observer loop and baseline dispatch overhead |
| `allocation` | Allocate and publish a 256-byte `byte[]`, write/read endpoints | TLAB bump-pointer speed, nursery turnover, card/SATB barriers |
| `roots` | Allocate and publish a 16-node linked list, traverse and sum all nodes | Object graph allocation, pointer chasing, write barriers, marking |
| `mixed` | Allocate 32 B–4,096 B `byte[]` plus a 1 MiB array every 4,096 ops | Immix line recycling + coalescing Large Object Space (LOS) |
| `reference-array` | Allocate a 4,097-element `Object[]` with `Node` endpoint markers | LOS reference arrays (sparse 2-slot writes), card-table scanning, selective LOS re-zeroing |
| `multi-thread` | 4 concurrent mutator threads (main + 3 helpers) mutating local and shared `Node` graphs & `byte[]` | Multi-threaded GC handshake coordination, concurrent write barriers, and allocator contention |
| `fragmentation` | Pre-populated ~20.5 MiB (~32% of 64 MiB heap) sparse old-gen survivors + short-lived churn + densely written `Object[4097]` | High live-set ratio, non-compacting Immix fragmentation, full GC reclamation, and full-card array zeroing |

Two measurement regimes are supported:

- **Saturation (`rate = 0`)**: Closed-loop throughput screen measuring maximum completed operations/second.
- **Scheduled arrival (`rate > 0`)**: Fixed offered arrival schedule measuring service latency, scheduled-arrival response latency (p50, p99, p99.9, p99.99, max), peak backlog, and unfinished work (unfinished operations are never silently dropped).

## Build and Run

Requires Linux or macOS (`--cgroup-parent` and acceptance qualification require Linux + GNU `/usr/bin/time`), Python 3.11+, and a local JDK 25+ installation (and `wasmtime` + `wasm32-wasip3` target for WASI runs).

```sh
# Build native benchmark driver
cargo build --release --locked -p ristretto_vm --example gc_compare

# Build WASI benchmark module (optional)
rustup target add wasm32-wasip3
cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example gc_compare

# Run harness unit tests
python3 -B -m unittest discover -s benchmarks/gc -p 'test_*.py'
python3 -B -m unittest discover -s benchmarks/gc/release -p 'test_*.py'

# Run full comparison against all 6 OpenJDK 25 GCs (Native JIT) + generate SVG graphs
python3 benchmarks/gc/run_openjdk_comparison.py \
  --mode native --jdk /absolute/path/to/jdk-25 \
  --cpus 0 2 --workers 2 --heap-mib 64 \
  --warmup 3 --seconds 5 --repeats 3 --timeout 120 --seed 42 \
  --raw-dir target/gc-openjdk-native \
  --out-json benchmarks/gc/results/native_results.json \
  --graphs-dir benchmarks/gc/results/graphs

# Run WASM/WASI (wasm32-wasip3 / Wasmtime) & Interpreter comparison + generate SVG graphs
python3 benchmarks/gc/run_openjdk_comparison.py \
  --mode wasi --jdk /absolute/path/to/jdk-25 \
  --wasm target/wasm32-wasip3/release/examples/gc_compare.wasm \
  --wasmtime "$(command -v wasmtime)" \
  --cpus 0 2 --workers 2 --heap-mib 64 \
  --warmup 2 --seconds 3 --repeats 3 --timeout 120 --seed 42 \
  --raw-dir target/gc-openjdk-wasi \
  --out-json benchmarks/gc/results/wasi_results.json \
  --graphs-dir benchmarks/gc/results/graphs

# Regenerate SVG graphs (pure Python stdlib, zero external dependencies) and PERFORMANCE.md
python3 benchmarks/gc/plot_openjdk_comparison.py benchmarks/gc/results/native_results.json --output benchmarks/gc/results/graphs
python3 benchmarks/gc/plot_openjdk_comparison.py benchmarks/gc/results/wasi_results.json --output benchmarks/gc/results/graphs --prefix wasi_
python3 benchmarks/gc/render_performance_md.py \
  --native benchmarks/gc/results/native_results.json \
  --wasi benchmarks/gc/results/wasi_results.json \
  --pause-audit benchmarks/gc/results/pause_audit.json \
  --output benchmarks/gc/PERFORMANCE.md
```

Results are written to the new `--output` / `--raw-dir` directory with raw JSONL logs (`raw.jsonl`), frozen metadata (`metadata.json`), source hashes (`integrity.json`), aggregated summaries (`summary.json`), and a Markdown table (`REPORT.md`). See [PERFORMANCE.md](PERFORMANCE.md) for current recorded results and SVG charts, and [ristretto_gc/ARCHITECTURE.md](../../ristretto_gc/ARCHITECTURE.md) for the Generational Immix collector architecture.
