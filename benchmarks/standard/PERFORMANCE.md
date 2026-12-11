# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)

Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — **Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 `-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).

All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)

| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |
|---|---:|---:|---:|---|
| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **24.7%** | 49.6% | GAP (<35%) |
| **AWFY Micro Geomean (9)** | ≥ 50.0% | **27.8%** | 61.6% | GAP (<35%) |
| **AWFY Macro Geomean (5)** | ≥ 50.0% | **15.2%** | 42.6% | GAP (<35%) |
| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **32.5%** | 39.2% | GAP (<35%) |
| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **5.7%** (best: 71.2%) | 6.2% | GAP |
| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **5 / 19** (≥50%), **7 / 19** (≥35%) | 11 / 19 | — |

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Intel(R) Core(TM) i9-14900 (32 logical CPUs) | Intel(R) Core(TM) i9-14900 |
| **Memory** | 63.7 GiB RAM | 63.7 GiB RAM |
| **OS / Platform** | `Windows-11-10.0.26300-SP0` | `Windows-11-10.0.26300-SP0` |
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
| `Bounce` | `awfy-micro` | **33.30** | 8.422 | 22.01 | **25.3%** | 3.95× | 66.1% | GAP (<35%) |
| `List` | `awfy-micro` | **70.12** | 12.02 | 16.02 | **17.1%** | 5.83× | 22.8% | GAP (<35%) |
| `Mandelbrot` | `awfy-micro` | **30.84** | 21.97 | 27.68 | **71.2%** | 1.40× | 89.8% | PASS (≥50%) |
| `NBody` | `awfy-micro` | **44.83** | 8.116 | 7.764 | **18.1%** | 5.52× | 17.3% | GAP (<35%) |
| `Permute` | `awfy-micro` | **46.96** | 16.92 | 15.64 | **36.0%** | 2.77× | 33.3% | FLOOR (35–50%) |
| `Queens` | `awfy-micro` | **23.60** | 9.041 | 21.64 | **38.3%** | 2.61× | 91.7% | FLOOR (35–50%) |
| `Sieve` | `awfy-micro` | **28.49** | 17.73 | 25.77 | **62.2%** | 1.61× | 90.5% | PASS (≥50%) |
| `Storage` | `awfy-micro` | **28.65** | 6.884 | 17.32 | **24.0%** | 4.16× | 60.5% | GAP (<35%) |
| `Towers` | `awfy-micro` | **21.41** | 1.840 | 4.219 | **8.6%** | 11.63× | 19.7% | GAP (<35%) |
| `CD` | `awfy-macro` | **56.44** | 7.109 | 19.39 | **12.6%** | 7.94× | 34.4% | GAP (<35%) |
| `DeltaBlue` | `awfy-macro` | **7.418** | 2.225 | 3.334 | **30.0%** | 3.33× | 44.9% | GAP (<35%) |
| `Havlak` | `awfy-macro` | **261.21** | 21.80 | 96.88 | **8.3%** | 11.98× | 37.1% | GAP (<35%) |
| `Json` | `awfy-macro` | **25.08** | 4.361 | 8.704 | **17.4%** | 5.75× | 34.7% | GAP (<35%) |
| `Richards` | `awfy-macro` | **223.24** | 32.95 | 64.51 | **14.8%** | 6.77× | 28.9% | GAP (<35%) |
| `SciMark_FFT` | `scimark2` | **14.99** | 8.684 | 10.60 | **58.0%** | 1.73× | 70.8% | PASS (≥50%) |
| `SciMark_SOR` | `scimark2` | **12.13** | 8.125 | 12.49 | **67.0%** | 1.49× | 103.0% | PASS (≥50%) |
| `SciMark_MonteCarlo` | `scimark2` | **25.68** | 1.471 | 23.57 | **5.7%** | 17.45× | 91.8% | GAP (<35%) |
| `SciMark_SparseMatMult` | `scimark2` | **8.823** | 5.162 | 6.169 | **58.5%** | 1.71× | 69.9% | PASS (≥50%) |
| `SciMark_LU` | `scimark2` | **10.95** | 3.063 | 9.239 | **28.0%** | 3.58× | 84.4% | GAP (<35%) |
| **Overall Geomean** | **All 19** | — | — | — | **24.7%** | 4.05× | 49.8% | **GAP (<35%)** |

### SciMark 2.0 Throughput (MFLOPS — higher is better)

| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |
|---|---:|---:|---:|---:|
| `SciMark_FFT` | **1,818.7** | 3,138.6 | 2,570.1 | **58.0%** |
| `SciMark_SOR` | **2,425.6** | 3,618.7 | 2,353.7 | **67.0%** |
| `SciMark_MonteCarlo` | **155.7** | 2,718.4 | 169.7 | **5.7%** |
| `SciMark_SparseMatMult` | **2,266.8** | 3,874.8 | 3,242.2 | **58.5%** |
| `SciMark_LU` | **3,044.3** | 10,884.0 | 3,607.8 | **28.0%** |

### Warmup Behavior & Time-to-Steady-State

![Warmup Curves](results/graphs/warmup_curves.svg)

| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |
|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | 1,827.1 | 18.24 | 2 | 2 | 1.7% | 3.8% |
| `List` | 78.16 | 14.28 | 1 | 2 | 2.1% | 2.4% |
| `Mandelbrot` | 31.56 | 30.90 | 1 | 3 | 10.6% | 0.9% |
| `NBody` | 63.51 | 12.77 | 2 | 2 | 2.9% | 3.0% |
| `Permute` | 53.68 | 21.63 | 1 | 2 | 6.3% | 2.1% |
| `Queens` | 29.43 | 12.47 | 2 | 2 | 2.3% | 4.3% |
| `Sieve` | 42.11 | 23.52 | 3 | 2 | 2.0% | 4.9% |
| `Storage` | 1,849.5 | 16.76 | 2 | 5 | 30.8% | 4.1% |
| `Towers` | 38.79 | 5.306 | 2 | 2 | 2.4% | 0.9% |
| `CD` | 2,252.3 | 36.41 | 2 | 7 | 5.1% | 9.8% |
| `DeltaBlue` | 2,501.6 | 29.36 | 9 | 5 | 64.1% | 14.2% |
| `Havlak` | 2,779.1 | 84.40 | 2 | 4 | 4.0% | 2.3% |
| `Json` | 223.91 | 14.48 | 3 | 5 | 3.2% | 11.8% |
| `Richards` | 2,314.3 | 48.24 | 2 | 2 | 0.9% | 2.1% |
| `SciMark_FFT` | 26.21 | 23.82 | 2 | 2 | 2.1% | 4.0% |
| `SciMark_SOR` | 13.30 | 14.54 | 1 | 3 | 2.3% | 2.0% |
| `SciMark_MonteCarlo` | 28.47 | 17.01 | 1 | 3 | 3.4% | 2.2% |
| `SciMark_SparseMatMult` | 9.791 | 9.914 | 1 | 3 | 2.4% | 2.8% |
| `SciMark_LU` | 13.85 | 15.94 | 2 | 3 | 2.4% | 1.8% |

### Whole-Process Peak RSS Memory (Native JIT)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |
|---|---:|---:|---:|---:|
| `Bounce` | **177.7 MiB** / 3 | 101.5 MiB | 98.0 MiB | 1.75× |
| `List` | **134.5 MiB** / 0 | 62.7 MiB | 59.5 MiB | 2.14× |
| `Mandelbrot` | **80.2 MiB** / 0 | 41.0 MiB | 38.1 MiB | 1.96× |
| `NBody` | **80.8 MiB** / 0 | 42.3 MiB | 38.3 MiB | 1.91× |
| `Permute` | **82.6 MiB** / 0 | 42.5 MiB | 39.1 MiB | 1.94× |
| `Queens` | **132.7 MiB** / 0 | 68.2 MiB | 64.0 MiB | 1.95× |
| `Sieve` | **151.2 MiB** / 9 | 168.8 MiB | 165.2 MiB | 0.90× |
| `Storage` | **365.7 MiB** / 40 | 195.8 MiB | 192.1 MiB | 1.87× |
| `Towers` | **82.3 MiB** / 0 | 42.4 MiB | 38.9 MiB | 1.94× |
| `CD` | **182.5 MiB** / 33 | 203.3 MiB | 193.2 MiB | 0.90× |
| `DeltaBlue` | **183.3 MiB** / 2 | 96.3 MiB | 92.8 MiB | 1.90× |
| `Havlak` | **400.2 MiB** / 66 | 209.8 MiB | 202.5 MiB | 1.91× |
| `Json` | **152.6 MiB** / 12 | 188.1 MiB | 167.0 MiB | 0.81× |
| `Richards` | **125.0 MiB** / 0 | 47.0 MiB | 41.9 MiB | 2.66× |
| `SciMark_FFT` | **86.0 MiB** / 0 | 42.0 MiB | 38.3 MiB | 2.05× |
| `SciMark_SOR` | **86.0 MiB** / 0 | 41.9 MiB | 38.2 MiB | 2.06× |
| `SciMark_MonteCarlo` | **86.5 MiB** / 0 | 41.9 MiB | 38.0 MiB | 2.06× |
| `SciMark_SparseMatMult` | **86.2 MiB** / 0 | 41.8 MiB | 38.3 MiB | 2.06× |
| `SciMark_LU` | **86.2 MiB** / 0 | 43.3 MiB | 38.5 MiB | 1.99× |
| **Suite Median** | **125.0 MiB** | 47.0 MiB | 41.9 MiB | 2.66× |

---

## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)

Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; never substituted for timing measurements).

| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Bounce` | 442 / 2516 | 1835.9 | 10600.7 | 14,339 | 3,294 | 12,575 | 0 |
| `List` | 73 / 1447 | 217.2 | 1210.5 | 1,079 | 423 | 1,588 | 0 |
| `Mandelbrot` | 67 / 1439 | 220.6 | 1224.9 | 926 | 387 | 1,483 | 0 |
| `NBody` | 80 / 1452 | 233.0 | 1278.7 | 1,010 | 480 | 1,633 | 0 |
| `Permute` | 68 / 1441 | 212.6 | 1189.9 | 944 | 408 | 1,498 | 0 |
| `Queens` | 68 / 1441 | 213.7 | 1195.8 | 915 | 408 | 1,483 | 0 |
| `Sieve` | 68 / 1446 | 196.7 | 1180.2 | 944 | 412 | 1,518 | 0 |
| `Storage` | 443 / 2519 | 1853.9 | 10630.6 | 14,502 | 3,296 | 12,585 | 0 |
| `Towers` | 72 / 1449 | 225.6 | 1258.8 | 1,003 | 402 | 1,618 | 0 |
| `CD` | 567 / 2594 | 2190.2 | 12597.1 | 17,960 | 4,379 | 15,396 | 0 |
| `DeltaBlue` | 676 / 2653 | 2498.1 | 14387.5 | 21,142 | 5,139 | 17,428 | 0 |
| `Havlak` | 664 / 2651 | 2486.6 | 14454.9 | 21,029 | 5,326 | 17,287 | 0 |
| `Json` | 107 / 1490 | 388.9 | 2208.4 | 1,784 | 431 | 2,082 | 0 |
| `Richards` | 525 / 2576 | 2070.0 | 12052.2 | 16,628 | 3,706 | 14,536 | 0 |
| `SciMark_FFT` | 87 / 1461 | 286.4 | 1597.9 | 1,025 | 410 | 1,810 | 1 |
| `SciMark_SOR` | 81 / 1462 | 277.4 | 1532.7 | 1,239 | 417 | 1,836 | 1 |
| `SciMark_MonteCarlo` | 80 / 1458 | 277.3 | 1537.3 | 1,257 | 499 | 1,824 | 1 |
| `SciMark_SparseMatMult` | 81 / 1462 | 274.4 | 1531.8 | 1,242 | 418 | 1,831 | 1 |
| `SciMark_LU` | 86 / 1464 | 282.9 | 1557.4 | 1,236 | 394 | 1,833 | 1 |

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode and scaled inner work counts.

![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)

![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)

| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |
|---|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | `awfy-micro` | **25.36** | 14.32 | 0.903 | 56.5% | 6.3% | **3.6%** |
| `List` | `awfy-micro` | **87.96** | 65.87 | 3.888 | 74.9% | 5.9% | **4.4%** |
| `Mandelbrot` | `awfy-micro` | **28.39** | 11.70 | 1.767 | 41.2% | 15.1% | **6.2%** |
| `NBody` | `awfy-micro` | **0.855** | 0.432 | 0.007 | 50.5% | 1.6% | **0.79%** |
| `Permute` | `awfy-micro` | **34.21** | 22.99 | 1.427 | 67.2% | 6.2% | **4.2%** |
| `Queens` | `awfy-micro` | **24.42** | 14.57 | 1.194 | 59.7% | 8.2% | **4.9%** |
| `Sieve` | `awfy-micro` | **27.02** | 8.994 | 1.081 | 33.3% | 12.0% | **4.0%** |
| `Storage` | `awfy-micro` | **169.71** | 78.17 | 3.233 | 46.1% | 4.1% | **1.9%** |
| `Towers` | `awfy-micro` | **86.93** | 63.01 | 3.916 | 72.5% | 6.2% | **4.5%** |
| `CD` | `awfy-macro` | **757.64** | 547.70 | 20.03 | 72.3% | 3.7% | **2.6%** |
| `DeltaBlue` | `awfy-macro` | **120.79** | 78.00 | 2.006 | 64.6% | 2.6% | **1.7%** |
| `Havlak` | `awfy-macro` | **77,831.0** | 32,834.9 | 872.72 | 42.2% | 2.7% | **1.1%** |
| `Json` | `awfy-macro` | **367.87** | 259.79 | 13.03 | 70.6% | 5.0% | **3.5%** |
| `Richards` | `awfy-macro` | **321.87** | 274.53 | 15.13 | 85.3% | 5.5% | **4.7%** |
| `SciMark_FFT` | `scimark2` | **50.06** | 17.43 | 2.159 | 34.8% | 12.4% | **4.3%** |
| `SciMark_SOR` | `scimark2` | **17.54** | 6.680 | 0.969 | 38.1% | 14.5% | **5.5%** |
| `SciMark_MonteCarlo` | `scimark2` | **70.79** | 60.12 | 1.645 | 84.9% | 2.7% | **2.3%** |
| `SciMark_SparseMatMult` | `scimark2` | **21.72** | 8.837 | 1.212 | 40.7% | 13.7% | **5.6%** |
| `SciMark_LU` | `scimark2` | **59.49** | 27.34 | 3.282 | 46.0% | 12.0% | **5.5%** |
| **Overall Geomean** | **All 19** | — | — | — | **54.4%** | **6.1%** | **3.3%** |

### Whole-Process Peak RSS Memory (WASI & Interpreter)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Runtime | Median Peak RSS (MiB) |
|---|---:|
| **Ristretto WASI (`wasm32-wasip3`)** | **105.1 MiB** |
| **Ristretto Native (Interp)** | **64.9 MiB** |
| **OpenJDK 25 (`-Xint`)** | 37.0 MiB |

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
