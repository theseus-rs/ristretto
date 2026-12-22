# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)

Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — **Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 `-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).

All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)

| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |
|---|---:|---:|---:|---|
| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **68.6%** | 45.4% | PASS (≥50%) |
| **AWFY Micro Geomean (9)** | ≥ 50.0% | **70.8%** | 59.8% | PASS (≥50%) |
| **AWFY Macro Geomean (5)** | ≥ 50.0% | **72.5%** | 39.3% | PASS (≥50%) |
| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **61.5%** | 31.8% | PASS (≥50%) |
| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **25.4%** (best: 134.2%) | 9.6% | GAP |
| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **16 / 19** (≥50%), **18 / 19** (≥35%) | 10 / 19 | — |

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Apple M3 Max (16 logical CPUs) | Apple M3 Max |
| **Memory** | 64.0 GiB RAM | 64.0 GiB RAM |
| **OS / Platform** | `macOS-27.2.1-arm64-arm-64bit-Mach-O` | `macOS-27.2.1-arm64-arm-64bit-Mach-O` |
| **Rust Toolchain** | `rustc 1.101.0 (4fe83d837 2026-12-22)` | `rustc 1.101.0 (4fe83d837 2026-12-22)` |
| **OpenJDK** | `openjdk version "25.0.5" 2026-10-20 LTS` (OpenJDK Runtime Environment Corretto-25.0.5.0.9 (build 25.0.5+9-LTS)) | `openjdk version "25.0.5" 2026-10-20 LTS` |
| **Wasmtime** | — | `wasmtime 48.0.11 (4a166e807 2026-12-04)` (`wasm32-wasip3`) |
| **Managed Heap Limit** | `256 MiB` (`-Xms256m -Xmx256m`) | `256 MiB` |
| **GC Worker Threads** | `2` (Ristretto native) / HotSpot G1 default | `0` (WASI cooperative) / `2` (Native Interp) / HotSpot `-Xint` |
| **Measurement Window** | `10` warmup + `10` measured iters × `3` forks (median) | `1` warmup + `2` measured iters × `3` forks (median) |
| **Run Integrity** | `171/171` passed, `inputs_unchanged=True` | `171/171` passed, `inputs_unchanged=True` |
| **Bytecode SHA-256** | `51fcf6485eb5b78a…` (104 Java 8 classes) | Identical bytecode (`51fcf6485eb5b78a…`) |

### Pinned Upstream Benchmark Sources

- **Are We Fast Yet (AWFY, MIT)**: `smarr/are-we-fast-yet` commit `d3faaf2f9a003c522d900f14acde245afc99c4f7` (archive SHA-256 `4f394e9d027735d0…`)
- **NIST SciMark 2.0 (Public Domain)**: `https://math.nist.gov/scimark2/scimark2src.zip` (archive SHA-256 `16481e1aa1fc9666…`)
- All benchmark algorithms execute **unmodified**; [`StandardBenchDriver.java`](StandardBenchDriver.java) runs fixed inner work units per iteration, verifies every benchmark's result checksum/residual, and emits per-iteration timing.

### Workloads

| Benchmark | Category | Description | Native JIT `inner` | WASI / Interp `inner` |
|---|---|---|---:|---:|
| `Bounce` | `awfy-micro` | 100 bouncing balls physics loop (arrays, branches, fields) | `1,500` | `5` |
| `List` | `awfy-micro` | Recursive Tak over singly linked lists (allocation, recursion) | `1,500` | `10` |
| `Mandelbrot` | `awfy-micro` | Mandelbrot fractal inner loop (double arithmetic, bit-packing) | `500` | `50` |
| `NBody` | `awfy-micro` | 5-body gravitational N-body simulation (doubles, Math.sqrt, fields) | `250,000` | `1` |
| `Permute` | `awfy-micro` | Recursive array permutations (recursion, array swaps) | `1,000` | `5` |
| `Queens` | `awfy-micro` | 8-Queens backtracking solver (boolean arrays, recursion) | `1,000` | `5` |
| `Sieve` | `awfy-micro` | Sieve of Eratosthenes to 5000 (tight boolean array loop) | `3,000` | `10` |
| `Storage` | `awfy-micro` | Recursive object tree allocation (GC nursery & write barriers) | `200` | `5` |
| `Towers` | `awfy-micro` | Recursive Towers of Hanoi with disk linked list | `100` | `5` |
| `CD` | `awfy-macro` | Aircraft collision detector (Red-Black tree, 2D/3D vectors, boxing) | `100` | `10` |
| `DeltaBlue` | `awfy-macro` | Incremental constraint solver (polymorphic virtual dispatch, OOP) | `2,000` | `100` |
| `Havlak` | `awfy-macro` | CFG loop finder (Vectors, IdentityDictionary, heavy allocation) | `15` | `1` |
| `Json` | `awfy-macro` | Pure-string recursive-descent JSON parser (String ops, allocations) | `10` | `1` |
| `Richards` | `awfy-macro` | OS task scheduler simulator (polymorphic tasks, queues, dispatch) | `100` | `1` |
| `SciMark_FFT` | `scimark2` | 1024-point complex radix-2 FFT forward + inverse (trig, double[]) | `512` | `4` |
| `SciMark_SOR` | `scimark2` | 100x100 Jacobi Successive Over-Relaxation stencil (double[][]) | `500` | `5` |
| `SciMark_MonteCarlo` | `scimark2` | Monte Carlo Pi integration (synchronized PRNG, double math) | `1,000,000` | `20,000` |
| `SciMark_SparseMatMult` | `scimark2` | 1000x1000 CSR sparse matrix-vector multiply (indirect indexing) | `2,000` | `20` |
| `SciMark_LU` | `scimark2` | 100x100 dense LU factorization with partial pivoting (double[][]) | `50` | `1` |

---

## 1. Native JIT Comparison: Ristretto Immix JIT vs. OpenJDK 25 C2 & C1

### Normalized Steady-State Performance (% of OpenJDK 25 C2 — higher is better)

![Normalized Performance vs OpenJDK 25 C2](results/graphs/normalized_vs_c2.svg)

![Category Geomean Breakdown](results/graphs/category_geomean.svg)

| Benchmark | Category | Ristretto JIT (ms) | OpenJDK C2 (ms) | OpenJDK C1 (ms) | Ristretto vs C2 | Slowdown vs C2 | Ristretto vs C1 | Status |
|---|---|---:|---:|---:|---:|---:|---:|---|
| `Bounce` | `awfy-micro` | **15.21** | 8.198 | 28.55 | **53.9%** | 1.86× | 187.6% | PASS (≥50%) |
| `List` | `awfy-micro` | **29.57** | 16.39 | 20.16 | **55.4%** | 1.80× | 68.2% | PASS (≥50%) |
| `Mandelbrot` | `awfy-micro` | **32.97** | 28.25 | 31.97 | **85.7%** | 1.17× | 97.0% | PASS (≥50%) |
| `NBody` | `awfy-micro` | **14.57** | 10.61 | 10.65 | **72.8%** | 1.37× | 73.1% | PASS (≥50%) |
| `Permute` | `awfy-micro` | **16.18** | 14.95 | 19.90 | **92.4%** | 1.08× | 123.0% | PASS (≥50%) |
| `Queens` | `awfy-micro` | **18.50** | 11.18 | 26.98 | **60.4%** | 1.66× | 145.8% | PASS (≥50%) |
| `Sieve` | `awfy-micro` | **24.02** | 23.02 | 26.88 | **95.8%** | 1.04× | 111.9% | PASS (≥50%) |
| `Storage` | `awfy-micro` | **9.929** | 9.499 | 26.14 | **95.7%** | 1.04× | 263.3% | PASS (≥50%) |
| `Towers` | `awfy-micro` | **4.590** | 2.139 | 4.357 | **46.6%** | 2.15× | 94.9% | FLOOR (35–50%) |
| `CD` | `awfy-macro` | **15.77** | 9.030 | 20.10 | **57.3%** | 1.75× | 127.5% | PASS (≥50%) |
| `DeltaBlue` | `awfy-macro` | **3.035** | 2.444 | 4.869 | **80.5%** | 1.24× | 160.4% | PASS (≥50%) |
| `Havlak` | `awfy-macro` | **48.48** | 23.44 | 171.52 | **48.4%** | 2.07× | 353.8% | FLOOR (35–50%) |
| `Json` | `awfy-macro` | **3.476** | 4.664 | 8.320 | **134.2%** | 0.74× | 239.4% | PASS (≥50%) |
| `Richards` | `awfy-macro` | **65.77** | 43.99 | 80.79 | **66.9%** | 1.50× | 122.8% | PASS (≥50%) |
| `SciMark_FFT` | `scimark2` | **12.35** | 8.972 | 15.47 | **72.7%** | 1.38× | 125.3% | PASS (≥50%) |
| `SciMark_SOR` | `scimark2` | **12.10** | 11.80 | 25.99 | **97.5%** | 1.02× | 214.9% | PASS (≥50%) |
| `SciMark_MonteCarlo` | `scimark2` | **6.036** | 1.536 | 15.97 | **25.4%** | 3.93× | 264.5% | GAP (<35%) |
| `SciMark_SparseMatMult` | `scimark2` | **8.281** | 6.253 | 9.860 | **75.5%** | 1.32× | 119.1% | PASS (≥50%) |
| `SciMark_LU` | `scimark2` | **4.204** | 2.706 | 13.31 | **64.4%** | 1.55× | 316.5% | PASS (≥50%) |
| **Overall Geomean** | **All 19** | — | — | — | **68.6%** | 1.46× | 151.2% | **PASS (≥50%)** |

### SciMark 2.0 Throughput (MFLOPS — higher is better)

| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |
|---|---:|---:|---:|---:|
| `SciMark_FFT` | **2,207.6** | 3,037.5 | 1,761.4 | **72.7%** |
| `SciMark_SOR` | **2,430.8** | 2,492.0 | 1,131.3 | **97.5%** |
| `SciMark_MonteCarlo` | **662.7** | 2,603.8 | 250.5 | **25.4%** |
| `SciMark_SparseMatMult` | **2,415.1** | 3,198.5 | 2,028.4 | **75.5%** |
| `SciMark_LU` | **7,929.1** | 12,318.0 | 2,505.1 | **64.4%** |

### Warmup Behavior & Time-to-Steady-State

![Warmup Curves](results/graphs/warmup_curves.svg)

| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |
|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | 21.65 | 17.99 | 2 | 2 | 0.9% | 2.3% |
| `List` | 34.22 | 17.80 | 2 | 1 | 0.5% | 1.9% |
| `Mandelbrot` | 34.74 | 32.55 | 1 | 2 | 0.7% | 1.0% |
| `NBody` | 22.22 | 15.00 | 2 | 2 | 0.6% | 1.1% |
| `Permute` | 29.13 | 19.32 | 4 | 2 | 2.8% | 1.5% |
| `Queens` | 24.68 | 14.64 | 2 | 2 | 1.3% | 2.5% |
| `Sieve` | 28.49 | 30.63 | 2 | 2 | 0.8% | 2.2% |
| `Storage` | 18.47 | 16.92 | 2 | 2 | 4.1% | 5.4% |
| `Towers` | 9.052 | 5.406 | 2 | 2 | 0.7% | 0.8% |
| `CD` | 66.08 | 33.22 | 3 | 3 | 0.9% | 7.5% |
| `DeltaBlue` | 136.96 | 25.59 | 10 | 10 | 17.6% | 4.1% |
| `Havlak` | 175.67 | 101.24 | 3 | 2 | 4.3% | 2.8% |
| `Json` | 62.72 | 12.97 | 3 | 6 | 13.6% | 7.8% |
| `Richards` | 86.34 | 54.99 | 2 | 2 | 1.9% | 1.0% |
| `SciMark_FFT` | 17.38 | 25.79 | 2 | 2 | 0.6% | 0.6% |
| `SciMark_SOR` | 27.31 | 24.12 | 3 | 10 | 3.6% | 5.0% |
| `SciMark_MonteCarlo` | 13.24 | 8.622 | 3 | 3 | 1.2% | 0.5% |
| `SciMark_SparseMatMult` | 14.34 | 10.64 | 3 | 2 | 2.3% | 0.8% |
| `SciMark_LU` | 8.150 | 16.38 | 2 | 3 | 0.8% | 0.9% |

### Whole-Process Peak RSS Memory (Native JIT)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |
|---|---:|---:|---:|---:|
| `Bounce` | **88.2 MiB** / 3 | 102.4 MiB | 98.9 MiB | 0.86× |
| `List` | **84.0 MiB** / 0 | 63.5 MiB | 60.4 MiB | 1.32× |
| `Mandelbrot` | **55.2 MiB** / 0 | 41.5 MiB | 39.1 MiB | 1.33× |
| `NBody` | **61.1 MiB** / 0 | 42.9 MiB | 39.4 MiB | 1.42× |
| `Permute` | **56.4 MiB** / 0 | 43.1 MiB | 40.0 MiB | 1.31× |
| `Queens` | **83.5 MiB** / 0 | 69.3 MiB | 65.0 MiB | 1.21× |
| `Sieve` | **89.8 MiB** / 9 | 170.3 MiB | 164.6 MiB | 0.53× |
| `Storage` | **102.7 MiB** / 31 | 196.8 MiB | 193.2 MiB | 0.52× |
| `Towers` | **56.1 MiB** / 0 | 43.4 MiB | 39.8 MiB | 1.29× |
| `CD` | **108.5 MiB** / 19 | 204.1 MiB | 194.2 MiB | 0.53× |
| `DeltaBlue` | **122.7 MiB** / 2 | 97.0 MiB | 94.1 MiB | 1.26× |
| `Havlak` | **283.6 MiB** / 40 | 214.3 MiB | 203.8 MiB | 1.32× |
| `Json` | **211.3 MiB** / 6 | 191.4 MiB | 166.7 MiB | 1.10× |
| `Richards` | **67.1 MiB** / 0 | 47.3 MiB | 42.8 MiB | 1.42× |
| `SciMark_FFT` | **57.0 MiB** / 0 | 42.6 MiB | 39.4 MiB | 1.34× |
| `SciMark_SOR` | **56.1 MiB** / 0 | 42.3 MiB | 39.2 MiB | 1.33× |
| `SciMark_MonteCarlo` | **57.2 MiB** / 0 | 42.6 MiB | 39.1 MiB | 1.34× |
| `SciMark_SparseMatMult` | **58.1 MiB** / 0 | 42.3 MiB | 39.1 MiB | 1.37× |
| `SciMark_LU` | **58.1 MiB** / 0 | 44.5 MiB | 39.5 MiB | 1.31× |
| **Suite Median** | **67.1 MiB** | 47.3 MiB | 42.8 MiB | 1.42× |

---

## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)

Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; never substituted for timing measurements).

| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Bounce` | 11 / 906 | 12.8 | 12.8 | 11,442 | 63 | 539 | 0 |
| `List` | 10 / 903 | 5.8 | 12.4 | 9,121 | 39 | 228 | 0 |
| `Mandelbrot` | 1 / 917 | 0.7 | 1.1 | 2 | 73 | 416 | 0 |
| `NBody` | 19 / 946 | 19.8 | 41.6 | 6,665 | 85 | 532 | 0 |
| `Permute` | 5 / 898 | 3.4 | 6.4 | 3,983 | 39 | 221 | 0 |
| `Queens` | 9 / 902 | 7.8 | 18.3 | 4,392 | 39 | 734 | 0 |
| `Sieve` | 5 / 898 | 3.7 | 6.8 | 8,288 | 39 | 213 | 0 |
| `Storage` | 11 / 903 | 5.6 | 14.9 | 2,836 | 58 | 1,371 | 0 |
| `Towers` | 12 / 905 | 8.1 | 21.9 | 4,575 | 48 | 248 | 0 |
| `CD` | 78 / 986 | 76.5 | 226.0 | 13,582 | 193 | 3,438 | 0 |
| `DeltaBlue` | 91 / 1026 | 96.6 | 292.8 | 116,673 | 278 | 19,563 | 0 |
| `Havlak` | 128 / 1025 | 204.4 | 624.4 | 38,849 | 271 | 4,515 | 0 |
| `Json` | 36 / 934 | 94.2 | 200.5 | 13,440 | 48 | 1,305 | 0 |
| `Richards` | 82 / 977 | 38.1 | 100.4 | 6,591 | 126 | 815 | 0 |
| `SciMark_FFT` | 6 / 941 | 4.2 | 9.3 | 4,103 | 56 | 2,349 | 1 |
| `SciMark_SOR` | 2 / 933 | 2.3 | 5.2 | 8,331 | 66 | 2,083 | 1 |
| `SciMark_MonteCarlo` | 3 / 928 | 4.1 | 8.0 | 5,726 | 47 | 2,799 | 1 |
| `SciMark_SparseMatMult` | 4 / 946 | 10.3 | 18.6 | 2,868 | 109 | 2,928 | 1 |
| `SciMark_LU` | 4 / 929 | 6.4 | 17.6 | 8,721 | 45 | 2,043 | 1 |

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode and scaled inner work counts.

![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)

![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)

| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |
|---|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | `awfy-micro` | **11.29** | 10.25 | 1.336 | 90.8% | 13.0% | **11.8%** |
| `List` | `awfy-micro` | **58.58** | 48.99 | 7.221 | 83.6% | 14.7% | **12.3%** |
| `Mandelbrot` | `awfy-micro` | **12.56** | 15.29 | 2.323 | 121.7% | 15.2% | **18.5%** |
| `NBody` | `awfy-micro` | **0.430** | 0.413 | 0.011 | 96.0% | 2.6% | **2.5%** |
| `Permute` | `awfy-micro` | **21.43** | 18.40 | 2.367 | 85.9% | 12.9% | **11.1%** |
| `Queens` | `awfy-micro` | **11.87** | 11.45 | 1.807 | 96.5% | 15.8% | **15.2%** |
| `Sieve` | `awfy-micro` | **11.10** | 14.47 | 1.298 | 130.4% | 9.0% | **11.7%** |
| `Storage` | `awfy-micro` | **29.71** | 25.21 | 5.592 | 84.9% | 22.2% | **18.8%** |
| `Towers` | `awfy-micro` | **69.35** | 48.95 | 7.606 | 70.6% | 15.5% | **11.0%** |
| `CD` | `awfy-macro` | **267.94** | 231.34 | 30.91 | 86.3% | 13.4% | **11.5%** |
| `DeltaBlue` | `awfy-macro` | **25.11** | 20.28 | 3.084 | 80.8% | 15.2% | **12.3%** |
| `Havlak` | `awfy-macro` | **10,533.6** | 8,139.7 | 1,438.5 | 77.3% | 17.7% | **13.7%** |
| `Json` | `awfy-macro` | **147.26** | 118.93 | 23.01 | 80.8% | 19.4% | **15.6%** |
| `Richards` | `awfy-macro` | **233.75** | 173.84 | 25.74 | 74.4% | 14.8% | **11.0%** |
| `SciMark_FFT` | `scimark2` | **22.09** | 24.53 | 3.142 | 111.0% | 12.8% | **14.2%** |
| `SciMark_SOR` | `scimark2` | **8.902** | 9.320 | 1.149 | 104.7% | 12.3% | **12.9%** |
| `SciMark_MonteCarlo` | `scimark2` | **39.72** | 29.67 | 2.378 | 74.7% | 8.0% | **6.0%** |
| `SciMark_SparseMatMult` | `scimark2` | **9.886** | 11.99 | 1.263 | 121.3% | 10.5% | **12.8%** |
| `SciMark_LU` | `scimark2` | **36.16** | 34.65 | 3.680 | 95.8% | 10.6% | **10.2%** |
| **Overall Geomean** | **All 19** | — | — | — | **91.6%** | **12.5%** | **11.4%** |

### Whole-Process Peak RSS Memory (WASI & Interpreter)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Runtime | Median Peak RSS (MiB) |
|---|---:|
| **Ristretto WASI (`wasm32-wasip3`)** | **125.6 MiB** |
| **Ristretto Native (Interp)** | **47.7 MiB** |
| **OpenJDK 25 (`-Xint`)** | 38.2 MiB |

---

## Reproducing Results & Regenerating Graphs

All harness, plotting, and report scripts use Python 3.11+ standard library only (cross-platform: Windows, Linux, macOS). Upstream AWFY and SciMark 2.0 sources are automatically downloaded and SHA-256 verified on first run.

### 1. Build Native, Execution-Profile & WASI Drivers

```sh
cargo build --release --locked -p ristretto_vm --example standard_bench
cargo build --release --locked -p ristretto_vm --features execution-profile --target-dir target/exec-profile --example standard_bench
rustup target add wasm32-wasip3
cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example standard_bench
```

### 2. Run Comparisons & Telemetry Profile

```sh
# Native JIT comparison vs OpenJDK 25 C2 (default) & C1
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode native --jdk "$JAVA_HOME" \
  --heap-mib 256 --workers 2 --warmup 10 --measured 10 --repeats 3 --seed 42 \
  --out-json benchmarks/standard/results/native_results.json \
  --graphs-dir benchmarks/standard/results/graphs

# WASM/WASI (wasm32-wasip3 / Wasmtime) & Native Interpreter vs OpenJDK 25 -Xint
# (On Windows hosts, also pass --wasm-jdk /path/to/linux-jdk-25 for POSIX WASI guest modules)
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode wasi --jdk "$JAVA_HOME" --wasmtime "$(command -v wasmtime)" \
  --heap-mib 256 --workers 2 --warmup 1 --measured 2 --repeats 3 --seed 42 \
  --out-json benchmarks/standard/results/wasi_results.json \
  --graphs-dir benchmarks/standard/results/graphs

# Diagnostic JIT execution profile
python3 benchmarks/standard/run_openjdk_comparison.py \
  --mode profile --jdk "$JAVA_HOME" \
  --heap-mib 256 --workers 2 --warmup 2 --measured 2 \
  --out-json benchmarks/standard/results/execution_profile.json
```

### 3. Regenerate SVG Graphs & This Report from Recorded JSON

```sh
python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/native_results.json --output benchmarks/standard/results/graphs
python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/wasi_results.json --output benchmarks/standard/results/graphs --prefix wasi_
python3 benchmarks/standard/render_performance_md.py \
  --native benchmarks/standard/results/native_results.json \
  --wasi benchmarks/standard/results/wasi_results.json \
  --profile benchmarks/standard/results/execution_profile.json \
  --output benchmarks/standard/PERFORMANCE.md
```
