# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)

Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — **Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 `-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).

All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)

| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |
|---|---:|---:|---:|---|
| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **64.9%** | 49.2% | PASS (≥50%) |
| **AWFY Micro Geomean (9)** | ≥ 50.0% | **61.9%** | 62.4% | PASS (≥50%) |
| **AWFY Macro Geomean (5)** | ≥ 50.0% | **64.4%** | 41.2% | PASS (≥50%) |
| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **71.4%** | 38.2% | PASS (≥50%) |
| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **35.9%** (best: 114.7%) | 6.1% | PASS |
| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **15 / 19** (≥50%), **19 / 19** (≥35%) | 9 / 19 | — |

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Intel(R) Core(TM) i9-14900 (32 logical CPUs) | Intel(R) Core(TM) i9-14900 |
| **Memory** | 61.5 GiB RAM | 61.5 GiB RAM |
| **OS / Platform** | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` |
| **Rust Toolchain** | `rustc 1.100.1 (20ddd0171 2026-11-25)` | `rustc 1.100.1 (20ddd0171 2026-11-25)` |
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
| `Bounce` | `awfy-micro` | **13.37** | 7.198 | 23.12 | **53.8%** | 1.86× | 172.9% | PASS (≥50%) |
| `List` | `awfy-micro` | **24.02** | 12.64 | 16.46 | **52.6%** | 1.90× | 68.5% | PASS (≥50%) |
| `Mandelbrot` | `awfy-micro` | **33.94** | 22.78 | 27.50 | **67.1%** | 1.49× | 81.0% | PASS (≥50%) |
| `NBody` | `awfy-micro` | **11.19** | 8.304 | 8.086 | **74.2%** | 1.35× | 72.2% | PASS (≥50%) |
| `Permute` | `awfy-micro` | **19.21** | 16.40 | 14.15 | **85.3%** | 1.17× | 73.6% | PASS (≥50%) |
| `Queens` | `awfy-micro` | **15.27** | 9.450 | 19.58 | **61.9%** | 1.62× | 128.2% | PASS (≥50%) |
| `Sieve` | `awfy-micro` | **20.31** | 17.90 | 23.65 | **88.1%** | 1.14× | 116.4% | PASS (≥50%) |
| `Storage` | `awfy-micro` | **12.24** | 6.084 | 16.32 | **49.7%** | 2.01× | 133.4% | FLOOR (35–50%) |
| `Towers` | `awfy-micro` | **4.505** | 1.836 | 4.116 | **40.8%** | 2.45× | 91.4% | FLOOR (35–50%) |
| `CD` | `awfy-macro` | **15.72** | 6.961 | 19.00 | **44.3%** | 2.26× | 120.8% | FLOOR (35–50%) |
| `DeltaBlue` | `awfy-macro` | **1.680** | 1.927 | 3.157 | **114.7%** | 0.87× | 187.9% | PASS (≥50%) |
| `Havlak` | `awfy-macro` | **53.50** | 19.18 | 83.57 | **35.9%** | 2.79× | 156.2% | FLOOR (35–50%) |
| `Json` | `awfy-macro` | **3.949** | 4.288 | 8.748 | **108.6%** | 0.92× | 221.5% | PASS (≥50%) |
| `Richards` | `awfy-macro` | **56.94** | 31.90 | 67.57 | **56.0%** | 1.78× | 118.7% | PASS (≥50%) |
| `SciMark_FFT` | `scimark2` | **11.41** | 8.372 | 10.94 | **73.4%** | 1.36× | 95.9% | PASS (≥50%) |
| `SciMark_SOR` | `scimark2` | **8.594** | 8.465 | 12.99 | **98.5%** | 1.01× | 151.1% | PASS (≥50%) |
| `SciMark_MonteCarlo` | `scimark2` | **2.112** | 1.468 | 24.19 | **69.5%** | 1.44× | 1145.6% | PASS (≥50%) |
| `SciMark_SparseMatMult` | `scimark2` | **8.505** | 4.864 | 6.339 | **57.2%** | 1.75× | 74.5% | PASS (≥50%) |
| `SciMark_LU` | `scimark2` | **4.990** | 3.228 | 9.178 | **64.7%** | 1.55× | 183.9% | PASS (≥50%) |
| **Overall Geomean** | **All 19** | — | — | — | **64.9%** | 1.54× | 132.1% | **PASS (≥50%)** |

### SciMark 2.0 Throughput (MFLOPS — higher is better)

| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |
|---|---:|---:|---:|---:|
| `SciMark_FFT` | **2,388.7** | 3,255.4 | 2,490.4 | **73.4%** |
| `SciMark_SOR` | **3,421.3** | 3,473.6 | 2,263.8 | **98.5%** |
| `SciMark_MonteCarlo` | **1,894.4** | 2,724.8 | 165.4 | **69.5%** |
| `SciMark_SparseMatMult` | **2,351.5** | 4,111.4 | 3,154.9 | **57.2%** |
| `SciMark_LU` | **6,680.0** | 10,326.5 | 3,632.0 | **64.7%** |

### Warmup Behavior & Time-to-Steady-State

![Warmup Curves](results/graphs/warmup_curves.svg)

| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |
|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | 183.38 | 18.35 | 2 | 2 | 2.6% | 7.1% |
| `List` | 64.99 | 15.60 | 2 | 2 | 1.5% | 1.9% |
| `Mandelbrot` | 35.52 | 34.77 | 1 | 3 | 2.2% | 2.1% |
| `NBody` | 18.59 | 18.69 | 2 | 2 | 2.5% | 0.1% |
| `Permute` | 22.61 | 23.25 | 2 | 2 | 7.0% | 2.0% |
| `Queens` | 24.50 | 15.19 | 2 | 2 | 2.4% | 2.0% |
| `Sieve` | 34.51 | 28.60 | 3 | 2 | 2.3% | 5.9% |
| `Storage` | 189.12 | 23.90 | 2 | 6 | 17.2% | 9.8% |
| `Towers` | 112.58 | 7.616 | 2 | 5 | 2.5% | 1.2% |
| `CD` | 305.36 | 40.76 | 2 | 3 | 8.1% | 24.0% |
| `DeltaBlue` | 536.70 | 20.58 | 12 | 9 | 12.4% | 6.4% |
| `Havlak` | 497.79 | 81.08 | 3 | 4 | 8.3% | 3.9% |
| `Json` | 71.63 | 16.60 | 3 | 5 | 23.8% | 24.7% |
| `Richards` | 238.59 | 45.60 | 2 | 2 | 1.5% | 2.9% |
| `SciMark_FFT` | 15.27 | 28.79 | 2 | 2 | 2.0% | 1.7% |
| `SciMark_SOR` | 9.746 | 18.02 | 1 | 3 | 1.8% | 3.3% |
| `SciMark_MonteCarlo` | 10.07 | 17.14 | 2 | 3 | 5.8% | 1.1% |
| `SciMark_SparseMatMult` | 9.516 | 11.86 | 1 | 3 | 1.9% | 4.8% |
| `SciMark_LU` | 8.544 | 19.03 | 2 | 3 | 0.9% | 1.1% |

### Whole-Process Peak RSS Memory (Native JIT)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |
|---|---:|---:|---:|---:|
| `Bounce` | **145.7 MiB** / 3 | 100.5 MiB | 96.8 MiB | 1.45× |
| `List` | **107.8 MiB** / 0 | 62.6 MiB | 59.3 MiB | 1.72× |
| `Mandelbrot` | **78.0 MiB** / 0 | 40.7 MiB | 38.0 MiB | 1.92× |
| `NBody` | **79.7 MiB** / 0 | 42.1 MiB | 38.1 MiB | 1.89× |
| `Permute` | **79.6 MiB** / 0 | 42.2 MiB | 38.8 MiB | 1.88× |
| `Queens` | **105.8 MiB** / 0 | 67.8 MiB | 63.9 MiB | 1.56× |
| `Sieve` | **113.0 MiB** / 9 | 166.6 MiB | 162.6 MiB | 0.68× |
| `Storage` | **211.4 MiB** / 33 | 194.7 MiB | 191.1 MiB | 1.09× |
| `Towers` | **78.9 MiB** / 0 | 42.2 MiB | 39.0 MiB | 1.87× |
| `CD` | **151.4 MiB** / 21 | 204.7 MiB | 192.5 MiB | 0.74× |
| `DeltaBlue` | **158.8 MiB** / 1 | 104.0 MiB | 91.9 MiB | 1.53× |
| `Havlak` | **303.9 MiB** / 40 | 216.9 MiB | 201.4 MiB | 1.40× |
| `Json` | **130.2 MiB** / 10 | 197.5 MiB | 165.5 MiB | 0.66× |
| `Richards` | **117.4 MiB** / 0 | 47.3 MiB | 41.2 MiB | 2.48× |
| `SciMark_FFT` | **77.6 MiB** / 0 | 41.8 MiB | 38.0 MiB | 1.86× |
| `SciMark_SOR` | **77.8 MiB** / 0 | 41.5 MiB | 37.8 MiB | 1.87× |
| `SciMark_MonteCarlo` | **77.5 MiB** / 0 | 41.5 MiB | 37.9 MiB | 1.87× |
| `SciMark_SparseMatMult` | **77.8 MiB** / 0 | 41.8 MiB | 37.8 MiB | 1.86× |
| `SciMark_LU` | **77.7 MiB** / 0 | 43.9 MiB | 38.0 MiB | 1.77× |
| **Suite Median** | **105.8 MiB** | 47.3 MiB | 41.2 MiB | 2.24× |

---

## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)

Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; never substituted for timing measurements).

| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Bounce` | 107 / 2440 | 137.3 | 369.7 | 1,827 | 811 | 84,284 | 0 |
| `List` | 16 / 1006 | 17.5 | 41.7 | 44,986 | 37 | 4,330 | 0 |
| `Mandelbrot` | 7 / 998 | 11.5 | 29.4 | 57 | 36 | 694 | 0 |
| `NBody` | 11 / 1011 | 16.4 | 46.4 | 46 | 38 | 753 | 0 |
| `Permute` | 10 / 1000 | 13.5 | 36.3 | 136 | 36 | 888 | 0 |
| `Queens` | 11 / 1001 | 15.6 | 42.8 | 44 | 36 | 2,362 | 0 |
| `Sieve` | 10 / 1001 | 13.9 | 34.3 | 95 | 36 | 803 | 0 |
| `Storage` | 105 / 2441 | 131.2 | 382.8 | 2,294 | 818 | 118,549 | 0 |
| `Towers` | 17 / 1008 | 21.9 | 51.7 | 312 | 37 | 10,656 | 0 |
| `CD` | 204 / 2522 | 248.6 | 744.3 | 11,137 | 1,126 | 176,915 | 0 |
| `DeltaBlue` | 243 / 2578 | 409.9 | 1304.6 | 36,838 | 1,432 | 261,361 | 0 |
| `Havlak` | 272 / 2588 | 401.3 | 1213.0 | 32,164 | 1,537 | 222,182 | 0 |
| `Json` | 62 / 1044 | 87.1 | 212.8 | 12,842 | 40 | 35,091 | 0 |
| `Richards` | 176 / 2498 | 164.9 | 470.8 | 7,916 | 994 | 131,646 | 0 |
| `SciMark_FFT` | 12 / 1024 | 32.2 | 74.4 | 192 | 37 | 1,436 | 1 |
| `SciMark_SOR` | 12 / 1025 | 34.4 | 85.0 | 15 | 38 | 1,009 | 1 |
| `SciMark_MonteCarlo` | 9 / 1022 | 25.3 | 63.1 | 3 | 37 | 1,058 | 1 |
| `SciMark_SparseMatMult` | 12 / 1025 | 39.0 | 84.8 | 15 | 38 | 1,033 | 1 |
| `SciMark_LU` | 17 / 1028 | 39.5 | 106.0 | 21 | 37 | 974 | 1 |

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode and scaled inner work counts.

![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)

![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)

| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |
|---|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | `awfy-micro` | **10.87** | 5.638 | 0.903 | 51.9% | 16.0% | **8.3%** |
| `List` | `awfy-micro` | **49.16** | 32.38 | 4.833 | 65.9% | 14.9% | **9.8%** |
| `Mandelbrot` | `awfy-micro` | **14.10** | 5.410 | 2.008 | 38.4% | 37.1% | **14.2%** |
| `NBody` | `awfy-micro` | **0.414** | 0.227 | 0.008 | 54.7% | 3.4% | **1.8%** |
| `Permute` | `awfy-micro` | **18.69** | 10.24 | 1.409 | 54.8% | 13.8% | **7.5%** |
| `Queens` | `awfy-micro` | **11.29** | 6.224 | 1.664 | 55.1% | 26.7% | **14.7%** |
| `Sieve` | `awfy-micro` | **12.41** | 4.676 | 1.104 | 37.7% | 23.6% | **8.9%** |
| `Storage` | `awfy-micro` | **67.37** | 50.04 | 3.446 | 74.3% | 6.9% | **5.1%** |
| `Towers` | `awfy-micro` | **52.03** | 34.32 | 4.057 | 66.0% | 11.8% | **7.8%** |
| `CD` | `awfy-macro` | **232.00** | 149.67 | 20.33 | 64.5% | 13.6% | **8.8%** |
| `DeltaBlue` | `awfy-macro` | **39.13** | 29.93 | 2.076 | 76.5% | 6.9% | **5.3%** |
| `Havlak` | `awfy-macro` | **23,148.6** | 17,645.2 | 878.39 | 76.2% | 5.0% | **3.8%** |
| `Json` | `awfy-macro` | **190.06** | 138.07 | 12.89 | 72.6% | 9.3% | **6.8%** |
| `Richards` | `awfy-macro` | **173.01** | 118.28 | 14.78 | 68.4% | 12.5% | **8.5%** |
| `SciMark_FFT` | `scimark2` | **22.46** | 9.376 | 2.989 | 41.7% | 31.9% | **13.3%** |
| `SciMark_SOR` | `scimark2` | **8.014** | 3.224 | 1.898 | 40.2% | 58.9% | **23.7%** |
| `SciMark_MonteCarlo` | `scimark2` | **39.00** | 29.29 | 2.017 | 75.1% | 6.9% | **5.2%** |
| `SciMark_SparseMatMult` | `scimark2` | **10.73** | 4.393 | 1.604 | 41.0% | 36.5% | **14.9%** |
| `SciMark_LU` | `scimark2` | **37.22** | 16.40 | 3.274 | 44.1% | 20.0% | **8.8%** |
| **Overall Geomean** | **All 19** | — | — | — | **56.1%** | **14.4%** | **8.1%** |

### Whole-Process Peak RSS Memory (WASI & Interpreter)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Runtime | Median Peak RSS (MiB) |
|---|---:|
| **Ristretto WASI (`wasm32-wasip3`)** | **115.3 MiB** |
| **Ristretto Native (Interp)** | **66.0 MiB** |
| **OpenJDK 25 (`-Xint`)** | 36.8 MiB |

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
