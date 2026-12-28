# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)

Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — **Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 `-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).

All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)

| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |
|---|---:|---:|---:|---|
| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **70.0%** | 49.6% | PASS (≥50%) |
| **AWFY Micro Geomean (9)** | ≥ 50.0% | **64.8%** | 62.6% | PASS (≥50%) |
| **AWFY Macro Geomean (5)** | ≥ 50.0% | **66.7%** | 41.4% | PASS (≥50%) |
| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **84.4%** | 39.1% | PASS (≥50%) |
| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **32.5%** (best: 150.5%) | 6.2% | GAP |
| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **15 / 19** (≥50%), **18 / 19** (≥35%) | 9 / 19 | — |

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Intel(R) Core(TM) i9-14900 (32 logical CPUs) | Intel(R) Core(TM) i9-14900 |
| **Memory** | 61.5 GiB RAM | 61.5 GiB RAM |
| **OS / Platform** | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` |
| **Rust Toolchain** | `rustc 1.101.0 (4fe83d837 2026-12-22)` | `rustc 1.101.0 (4fe83d837 2026-12-22)` |
| **OpenJDK** | `openjdk version "25.0.5.1" 2026-11-17 LTS` (OpenJDK Runtime Environment Corretto-25.0.5.1.2 (build 25.0.5.1+2-LTS)) | `openjdk version "25.0.5.1" 2026-11-17 LTS` |
| **Wasmtime** | — | `wasmtime 51.0.0 (32656dc48 2026-11-20)` (`wasm32-wasip3`) |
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
| `Bounce` | `awfy-micro` | **11.58** | 7.122 | 21.97 | **61.5%** | 1.63× | 189.7% | PASS (≥50%) |
| `List` | `awfy-micro` | **20.10** | 12.12 | 15.81 | **60.3%** | 1.66× | 78.7% | PASS (≥50%) |
| `Mandelbrot` | `awfy-micro` | **29.37** | 21.81 | 27.46 | **74.3%** | 1.35× | 93.5% | PASS (≥50%) |
| `NBody` | `awfy-micro` | **11.23** | 8.131 | 8.078 | **72.4%** | 1.38× | 71.9% | PASS (≥50%) |
| `Permute` | `awfy-micro` | **18.41** | 16.35 | 13.50 | **88.8%** | 1.13× | 73.4% | PASS (≥50%) |
| `Queens` | `awfy-micro` | **14.70** | 9.469 | 19.31 | **64.4%** | 1.55× | 131.4% | PASS (≥50%) |
| `Sieve` | `awfy-micro` | **22.47** | 17.65 | 23.08 | **78.5%** | 1.27× | 102.7% | PASS (≥50%) |
| `Storage` | `awfy-micro` | **12.79** | 5.891 | 16.06 | **46.1%** | 2.17× | 125.6% | FLOOR (35–50%) |
| `Towers` | `awfy-micro` | **3.745** | 1.833 | 4.096 | **48.9%** | 2.04× | 109.4% | FLOOR (35–50%) |
| `CD` | `awfy-macro` | **13.92** | 6.746 | 18.56 | **48.4%** | 2.06× | 133.3% | FLOOR (35–50%) |
| `DeltaBlue` | `awfy-macro` | **1.262** | 1.900 | 3.102 | **150.5%** | 0.66× | 245.7% | PASS (≥50%) |
| `Havlak` | `awfy-macro` | **59.55** | 19.33 | 84.67 | **32.5%** | 3.08× | 142.2% | GAP (<35%) |
| `Json` | `awfy-macro` | **4.672** | 4.270 | 8.631 | **91.4%** | 1.09× | 184.7% | PASS (≥50%) |
| `Richards` | `awfy-macro` | **52.65** | 32.19 | 66.60 | **61.1%** | 1.64× | 126.5% | PASS (≥50%) |
| `SciMark_FFT` | `scimark2` | **10.22** | 8.516 | 10.50 | **83.3%** | 1.20× | 102.7% | PASS (≥50%) |
| `SciMark_SOR` | `scimark2` | **8.362** | 8.090 | 12.34 | **96.8%** | 1.03× | 147.5% | PASS (≥50%) |
| `SciMark_MonteCarlo` | `scimark2` | **2.023** | 1.455 | 23.58 | **71.9%** | 1.39× | 1165.6% | PASS (≥50%) |
| `SciMark_SparseMatMult` | `scimark2` | **6.178** | 4.841 | 6.209 | **78.4%** | 1.28× | 100.5% | PASS (≥50%) |
| `SciMark_LU` | `scimark2` | **3.390** | 3.201 | 8.901 | **94.4%** | 1.06× | 262.6% | PASS (≥50%) |
| **Overall Geomean** | **All 19** | — | — | — | **70.0%** | 1.43× | 141.1% | **PASS (≥50%)** |

### SciMark 2.0 Throughput (MFLOPS — higher is better)

| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |
|---|---:|---:|---:|---:|
| `SciMark_FFT` | **2,666.0** | 3,200.3 | 2,595.4 | **83.3%** |
| `SciMark_SOR` | **3,516.6** | 3,634.4 | 2,383.2 | **96.8%** |
| `SciMark_MonteCarlo` | **1,977.0** | 2,748.7 | 169.6 | **71.9%** |
| `SciMark_SparseMatMult` | **3,237.4** | 4,131.6 | 3,221.2 | **78.4%** |
| `SciMark_LU` | **9,834.2** | 10,414.3 | 3,744.8 | **94.4%** |

### Warmup Behavior & Time-to-Steady-State

![Warmup Curves](results/graphs/warmup_curves.svg)

| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |
|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | 38.40 | 17.87 | 6 | 10 | 2.7% | 7.4% |
| `List` | 26.89 | 17.36 | 2 | 2 | 5.6% | 1.3% |
| `Mandelbrot` | 31.79 | 34.00 | 1 | 3 | 1.4% | 0.9% |
| `NBody` | 18.31 | 14.51 | 2 | 2 | 1.9% | 2.6% |
| `Permute` | 22.69 | 25.01 | 2 | 2 | 2.9% | 1.5% |
| `Queens` | 22.15 | 15.54 | 2 | 2 | 2.0% | 4.5% |
| `Sieve` | 22.48 | 27.22 | 1 | 2 | 2.0% | 5.4% |
| `Storage` | 46.37 | 21.56 | 2 | 6 | 1.9% | 11.9% |
| `Towers` | 9.691 | 6.417 | 2 | 2 | 2.6% | 9.2% |
| `CD` | 83.02 | 39.15 | 2 | 8 | 4.9% | 23.6% |
| `DeltaBlue` | 136.32 | 20.84 | 13 | 9 | 20.1% | 10.3% |
| `Havlak` | 168.83 | 90.13 | 2 | 4 | 17.1% | 4.3% |
| `Json` | 32.01 | 16.47 | 3 | 5 | 40.1% | 24.9% |
| `Richards` | 88.55 | 44.95 | 2 | 2 | 3.7% | 1.4% |
| `SciMark_FFT` | 19.70 | 26.15 | 2 | 2 | 16.3% | 14.0% |
| `SciMark_SOR` | 14.53 | 19.87 | 3 | 3 | 2.3% | 2.4% |
| `SciMark_MonteCarlo` | 9.168 | 16.35 | 4 | 3 | 0.7% | 11.1% |
| `SciMark_SparseMatMult` | 14.18 | 13.15 | 3 | 3 | 1.9% | 1.9% |
| `SciMark_LU` | 9.946 | 16.55 | 2 | 4 | 2.2% | 2.0% |

### Whole-Process Peak RSS Memory (Native JIT)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |
|---|---:|---:|---:|---:|
| `Bounce` | **115.3 MiB** / 3 | 100.5 MiB | 97.1 MiB | 1.15× |
| `List` | **94.3 MiB** / 0 | 62.6 MiB | 59.0 MiB | 1.51× |
| `Mandelbrot` | **65.5 MiB** / 0 | 40.9 MiB | 37.6 MiB | 1.60× |
| `NBody` | **69.3 MiB** / 0 | 40.9 MiB | 37.8 MiB | 1.69× |
| `Permute` | **65.6 MiB** / 0 | 41.5 MiB | 38.8 MiB | 1.58× |
| `Queens` | **94.1 MiB** / 0 | 67.9 MiB | 63.6 MiB | 1.39× |
| `Sieve` | **99.1 MiB** / 9 | 166.5 MiB | 162.5 MiB | 0.59× |
| `Storage` | **129.1 MiB** / 30 | 195.2 MiB | 191.1 MiB | 0.66× |
| `Towers` | **67.9 MiB** / 0 | 42.1 MiB | 38.1 MiB | 1.61× |
| `CD` | **140.5 MiB** / 19 | 206.6 MiB | 191.9 MiB | 0.68× |
| `DeltaBlue` | **169.1 MiB** / 1 | 100.2 MiB | 91.7 MiB | 1.69× |
| `Havlak` | **327.8 MiB** / 40 | 215.4 MiB | 201.1 MiB | 1.52× |
| `Json` | **221.5 MiB** / 7 | 195.4 MiB | 166.1 MiB | 1.13× |
| `Richards` | **91.1 MiB** / 0 | 46.4 MiB | 41.1 MiB | 1.97× |
| `SciMark_FFT` | **72.6 MiB** / 0 | 41.6 MiB | 38.1 MiB | 1.74× |
| `SciMark_SOR` | **65.2 MiB** / 0 | 41.9 MiB | 37.5 MiB | 1.56× |
| `SciMark_MonteCarlo` | **66.3 MiB** / 0 | 41.9 MiB | 37.6 MiB | 1.58× |
| `SciMark_SparseMatMult` | **72.3 MiB** / 0 | 41.9 MiB | 37.8 MiB | 1.72× |
| `SciMark_LU` | **70.0 MiB** / 0 | 43.9 MiB | 38.0 MiB | 1.60× |
| **Suite Median** | **91.1 MiB** | 46.4 MiB | 41.1 MiB | 1.97× |

---

## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)

Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; never substituted for timing measurements).

| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Bounce` | 21 / 1237 | 15.8 | 32.4 | 3,734 | 2,561 | 1,405 | 0 |
| `List` | 12 / 896 | 11.3 | 21.9 | 6,316 | 498 | 448 | 0 |
| `Mandelbrot` | 3 / 890 | 2.2 | 3.4 | 31 | 456 | 454 | 0 |
| `NBody` | 21 / 916 | 16.5 | 23.8 | 4,756 | 974 | 555 | 0 |
| `Permute` | 7 / 907 | 5.6 | 9.9 | 1,705 | 517 | 947 | 0 |
| `Queens` | 11 / 895 | 12.7 | 24.9 | 2,611 | 467 | 912 | 0 |
| `Sieve` | 7 / 892 | 6.1 | 10.1 | 1,080 | 706 | 467 | 0 |
| `Storage` | 27 / 1244 | 32.2 | 67.9 | 3,656 | 3,804 | 2,839 | 0 |
| `Towers` | 14 / 893 | 18.3 | 29.9 | 7,487 | 577 | 338 | 0 |
| `CD` | 121 / 1327 | 106.7 | 335.0 | 19,994 | 7,617 | 6,211 | 0 |
| `DeltaBlue` | 192 / 1443 | 215.5 | 701.6 | 68,747 | 15,131 | 23,921 | 0 |
| `Havlak` | 198 / 1426 | 256.8 | 846.6 | 47,336 | 17,487 | 11,092 | 0 |
| `Json` | 62 / 933 | 82.1 | 188.3 | 12,056 | 9,498 | 6,628 | 0 |
| `Richards` | 105 / 1285 | 72.5 | 164.2 | 8,889 | 3,292 | 3,651 | 0 |
| `SciMark_FFT` | 18 / 946 | 22.6 | 46.2 | 2,413 | 987 | 2,735 | 1 |
| `SciMark_SOR` | 4 / 918 | 4.2 | 7.8 | 8,357 | 488 | 2,173 | 1 |
| `SciMark_MonteCarlo` | 5 / 916 | 4.8 | 7.5 | 34 | 527 | 1,314 | 1 |
| `SciMark_SparseMatMult` | 10 / 933 | 14.3 | 30.3 | 42 | 344 | 2,321 | 1 |
| `SciMark_LU` | 6 / 926 | 7.9 | 18.0 | 10,090 | 1,269 | 2,195 | 1 |

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode and scaled inner work counts.

![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)

![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)

| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |
|---|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | `awfy-micro` | **10.45** | 5.179 | 0.992 | 49.6% | 19.2% | **9.5%** |
| `List` | `awfy-micro` | **47.13** | 34.73 | 3.997 | 73.7% | 11.5% | **8.5%** |
| `Mandelbrot` | `awfy-micro` | **12.59** | 4.468 | 3.268 | 35.5% | 73.1% | **25.9%** |
| `NBody` | `awfy-micro` | **0.396** | 0.213 | 0.011 | 53.8% | 5.2% | **2.8%** |
| `Permute` | `awfy-micro` | **17.66** | 9.713 | 1.785 | 55.0% | 18.4% | **10.1%** |
| `Queens` | `awfy-micro` | **10.89** | 5.978 | 1.791 | 54.9% | 30.0% | **16.4%** |
| `Sieve` | `awfy-micro` | **11.12** | 4.051 | 1.647 | 36.4% | 40.7% | **14.8%** |
| `Storage` | `awfy-micro` | **23.89** | 17.10 | 3.487 | 71.6% | 20.4% | **14.6%** |
| `Towers` | `awfy-micro` | **50.94** | 36.54 | 4.348 | 71.7% | 11.9% | **8.5%** |
| `CD` | `awfy-macro` | **221.46** | 142.87 | 20.28 | 64.5% | 14.2% | **9.2%** |
| `DeltaBlue` | `awfy-macro` | **18.30** | 13.95 | 2.047 | 76.2% | 14.7% | **11.2%** |
| `Havlak` | `awfy-macro` | **7,416.6** | 5,482.3 | 861.15 | 73.9% | 15.7% | **11.6%** |
| `Json` | `awfy-macro` | **125.61** | 82.10 | 12.73 | 65.4% | 15.5% | **10.1%** |
| `Richards` | `awfy-macro` | **174.14** | 122.26 | 14.74 | 70.2% | 12.1% | **8.5%** |
| `SciMark_FFT` | `scimark2` | **20.39** | 8.398 | 2.264 | 41.2% | 27.0% | **11.1%** |
| `SciMark_SOR` | `scimark2` | **7.056** | 2.825 | 1.225 | 40.0% | 43.4% | **17.4%** |
| `SciMark_MonteCarlo` | `scimark2` | **40.62** | 27.90 | 1.645 | 68.7% | 5.9% | **4.0%** |
| `SciMark_SparseMatMult` | `scimark2` | **9.685** | 3.662 | 1.271 | 37.8% | 34.7% | **13.1%** |
| `SciMark_LU` | `scimark2` | **32.61** | 13.28 | 3.200 | 40.7% | 24.1% | **9.8%** |
| **Overall Geomean** | **All 19** | — | — | — | **55.0%** | **18.8%** | **10.3%** |

### Whole-Process Peak RSS Memory (WASI & Interpreter)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Runtime | Median Peak RSS (MiB) |
|---|---:|
| **Ristretto WASI (`wasm32-wasip3`)** | **120.8 MiB** |
| **Ristretto Native (Interp)** | **55.4 MiB** |
| **OpenJDK 25 (`-Xint`)** | 36.7 MiB |

---

## 4. Cold Startup & First-Iteration Latency

Median wall-clock latency across `5` cold process launches per runtime (`Linux-7.0.0-44-generic-x86_64`) comparing Ristretto (JIT, JIT + CDS, Interp + CDS, WASI, WASI AOT + CDS) against OpenJDK 25 (C2 default, C1 Tier-1, `-Xint`). Cold startup is measured orthogonally and is **excluded** from the 19-benchmark steady-state compute geometric mean above.

![Cold Startup Comparison](results/graphs/startup_comparison.svg)

| Benchmark | Description | Ristretto JIT + CDS (ms) | Ristretto JIT (ms) | OpenJDK C2 (ms) | JIT + CDS / C2 | Ristretto WASI AOT + CDS (ms) | Ristretto WASI (ms) |
|---|---|---:|---:|---:|---:|---:|---:|
| `HelloWorld` | Minimal cold JVM boot + System.out.println | **41.42** | 66.86 | 16.82 | 2.46× | 37.16 | 114.63 |
| `ClassLoadBurst` | Cold loading of ~120 java.base classes with sparse method invocation | **158.10** | 192.96 | 44.22 | 3.58× | 293.10 | 365.12 |
| `StartupToFirstIter` | Cold JVM boot + first iteration (sieve, HashMap, StringBuilder, sort) | **52.92** | 87.73 | 18.71 | 2.83× | 42.72 | 117.75 |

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

# Cold Startup & First-Iteration Latency (+ CDS / WASI AOT)
python3 benchmarks/standard/run_startup_benchmarks.py \
  --jdk "$JAVA_HOME" --wasmtime "$(command -v wasmtime)" --repeats 5 \
  --out-json benchmarks/standard/results/startup_results.json \
  --out-svg benchmarks/standard/results/graphs/startup_comparison.svg
```

### 3. Regenerate SVG Graphs & This Report from Recorded JSON

```sh
python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/native_results.json --output benchmarks/standard/results/graphs
python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/wasi_results.json --output benchmarks/standard/results/graphs --prefix wasi_
python3 benchmarks/standard/render_performance_md.py \
  --native benchmarks/standard/results/native_results.json \
  --wasi benchmarks/standard/results/wasi_results.json \
  --profile benchmarks/standard/results/execution_profile.json \
  --startup benchmarks/standard/results/startup_results.json \
  --output benchmarks/standard/PERFORMANCE.md
```
