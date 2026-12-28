# Ristretto Standard Performance Benchmark Suite (AWFY + SciMark 2.0)

Cross-platform (Windows, Linux, macOS) benchmark harness comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (C2 default, C1 Tier-1, and `-Xint`) across **19 unmodified standard JVM benchmarks**:

- **Are We Fast Yet (AWFY, 14 benchmarks — MIT)**: `Bounce`, `List`, `Mandelbrot`, `NBody`, `Permute`, `Queens`, `Sieve`, `Storage`, `Towers` (micro) and `CD`, `DeltaBlue`, `Havlak`, `Json`, `Richards` (macro).
- **NIST SciMark 2.0 (5 numeric kernels — Public Domain)**: `SciMark_FFT`, `SciMark_SOR`, `SciMark_MonteCarlo`, `SciMark_SparseMatMult`, `SciMark_LU`.

See [PERFORMANCE.md](PERFORMANCE.md) for current recorded results, SVG charts, cold startup
measurements, and JIT telemetry audit.

## Suite Scope & Related Benchmarks

This suite is intentionally scoped to **pure compute & OOP steady-state execution** on identical
Java 8 bytecode across Native JIT, Native Interp, and WASI (`wasm32-wasip3`). Larger application
suites, subsystem microbenchmarks, and cold startup are measured and reported with their own
dedicated charts and per-suite geometric means rather than pooled into this suite's compute geomean:

- **Cold Startup & First-Iteration Latency**: [`run_startup_benchmarks.py`](run_startup_benchmarks.py) (separate section in [PERFORMANCE.md](PERFORMANCE.md))
- **Application Suites**: [DaCapo 23.11 Chopin](../dacapo/README.md) & [Renaissance 0.16](../renaissance/README.md) (Java 11+, multi-fork per-suite geomeans)
- **Subsystem Microbenchmarks**: [JMH Suite](../jmh/README.md) (Java 8–25 LTS, per-category geomeans)
- **Suite-Level Overview Charts & Reports**: [`../plot_app_suites.py`](../plot_app_suites.py) & [`../render_app_performance_md.py`](../render_app_performance_md.py)

## Zero-Vendor Upstream Sources

Third-party Java sources are **not committed** into this repository. On first run, [`fetch_and_build.py`](fetch_and_build.py) downloads the pinned upstream archives into a gitignored `.cache/` directory, verifies exact SHA-256 digests, and compiles all 19 benchmarks plus [`StandardBenchDriver.java`](StandardBenchDriver.java) once with `javac --release 8`.

## Quick Start

Requires Python 3.11+ (stdlib only — zero external packages), Rust/Cargo, a local OpenJDK 25+ installation, and `wasmtime` + `wasm32-wasip3` target for WASI runs.

```sh
# 1. Build Ristretto benchmark drivers
cargo build --release --locked -p ristretto_vm --example standard_bench
cargo build --release --locked -p ristretto_vm --features execution-profile --target-dir target/exec-profile --example standard_bench
rustup target add wasm32-wasip3
cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example standard_bench

# 2. Run unit tests
python3 -B -m unittest discover -s benchmarks/standard -p 'test_*.py'

# 3. Run Native JIT comparison vs OpenJDK 25 C2 & C1
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode native --jdk /path/to/jdk-25 \
  --heap-mib 256 --workers 2 --warmup 10 --measured 10 --repeats 3 --seed 42 \
  --out-json benchmarks/standard/results/native_results.json \
  --graphs-dir benchmarks/standard/results/graphs

# 4. Run WASI (wasm32-wasip3) & Native Interpreter vs OpenJDK 25 -Xint
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode wasi --jdk /path/to/jdk-25 --wasmtime /path/to/wasmtime \
  --heap-mib 256 --workers 2 --warmup 1 --measured 2 --repeats 3 --timeout 360 --seed 42 \
  --out-json benchmarks/standard/results/wasi_results.json \
  --graphs-dir benchmarks/standard/results/graphs

# 4b. Run live Cranelift-to-Wasm JIT (wasm32-wasip3 via Node.js/jco) vs OpenJDK 25 C2 & C1
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode wasi-jit --jdk /path/to/jdk-25 --wasmtime /path/to/wasmtime \
  --wasi-jit-wasm target/wasm32-wasip3/release/examples/wasm_jit_guest.wasm \
  --heap-mib 256 --workers 0 --warmup 5 --measured 5 --repeats 3 --seed 42 \
  --out-json benchmarks/standard/results/wasi_jit_results.json \
  --graphs-dir benchmarks/standard/results/graphs

# 5. Capture diagnostic JIT execution profile
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode profile --jdk /path/to/jdk-25 \
  --heap-mib 256 --workers 2 --warmup 5 --measured 5 \
  --out-json benchmarks/standard/results/execution_profile.json

# 6. Run Cold Startup & First-Iteration Latency Benchmarks
python3 benchmarks/standard/run_startup_benchmarks.py \
  --jdk /path/to/jdk-25 --wasmtime /path/to/wasmtime --repeats 5 \
  --out-json benchmarks/standard/results/startup_results.json \
  --out-svg benchmarks/standard/results/graphs/startup_comparison.svg

# 7. Regenerate SVG graphs & PERFORMANCE.md from recorded JSON
python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/native_results.json --output benchmarks/standard/results/graphs
python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/wasi_results.json --output benchmarks/standard/results/graphs --prefix wasi_
python3 benchmarks/standard/render_performance_md.py \
  --native benchmarks/standard/results/native_results.json \
  --wasi benchmarks/standard/results/wasi_results.json \
  --profile benchmarks/standard/results/execution_profile.json \
  --startup benchmarks/standard/results/startup_results.json \
  --output benchmarks/standard/PERFORMANCE.md
```
