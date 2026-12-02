# Ristretto GC Benchmark Suite

End-to-end GC comparison harness executing identical Java 8 bytecode ([GcBench.java](GcBench.java)) across Ristretto (native JIT, native interpreted, and `wasm32-wasip2` / Wasmtime) and HotSpot OpenJDK GC implementations.

## Workloads

All allocation workloads escape into a static root array, validate element integrity on every operation, and run a post-measurement full-retention audit plus exact checksum verification in `report.py`:

| Workload | Operation | What It Exercises |
|---|---|---|
| `control` | Volatile scalar publication with no workload allocation | Timer/observer loop and baseline dispatch overhead |
| `allocation` | Allocate and publish a 256-byte `byte[]`, write/read endpoints | TLAB bump-pointer speed, nursery turnover, card/SATB barriers |
| `roots` | Allocate and publish a 16-node linked list, traverse and sum all nodes | Object graph allocation, pointer chasing, write barriers, marking |
| `mixed` | Allocate 32 B–4,096 B `byte[]` plus a 1 MiB array every 4,096 ops | Immix line recycling + coalescing Large Object Space (LOS) |
| `reference-array` | Allocate a 4,097-element `Object[]` with `Node` endpoint markers | LOS reference arrays, card-table scanning, LOS reclamation & zeroing |

Two measurement regimes are supported:

- **Saturation (`rate = 0`)**: Closed-loop throughput screen measuring maximum completed operations/second.
- **Scheduled arrival (`rate > 0`)**: Fixed offered arrival schedule measuring service latency, scheduled-arrival response latency (p50, p99, p99.9, p99.99, max), peak backlog, and unfinished work (unfinished operations are never silently dropped).

## Build and Run

Requires Linux, Python 3.11+, GNU `/usr/bin/time`, and a local JDK 24+ installation (and `wasmtime` + `wasm32-wasip2` target for WASI runs).

```sh
# Build native benchmark driver
cargo build --release --locked -p ristretto_vm --example gc_compare

# Build WASI benchmark module (optional)
rustup target add wasm32-wasip2
cargo build --release --locked -p ristretto_vm --target wasm32-wasip2 --example gc_compare

# Run harness unit tests
python3 -B -m unittest discover -s benchmarks/gc -p 'test_*.py'
python3 -B -m unittest discover -s benchmarks/gc/release -p 'test_*.py'

# Run a paired screen with run.py
python3 benchmarks/gc/run.py \
  --jdk /absolute/path/to/jdk-25 \
  --cpus 0 2 --workers 2 --heap-mib 64 \
  --seconds 10 --warmup 3 --repeats 3 --timeout 120 \
  --runtimes ristretto-candidate-jit g1 zgc \
  --workloads control allocation roots mixed reference-array \
  --rates 0 \
  --output target/gc-comparison
```

Results are written to the new `--output` directory with raw JSONL logs (`raw.jsonl`), frozen metadata (`metadata.json`), source hashes (`integrity.json`), aggregated summaries (`summary.json`), and a Markdown table (`REPORT.md`).

See [ristretto_gc/ARCHITECTURE.md](../../ristretto_gc/ARCHITECTURE.md) for the Generational Immix collector architecture.
