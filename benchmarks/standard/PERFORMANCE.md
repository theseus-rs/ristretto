# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)

Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — **Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 `-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).

All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)

| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |
|---|---:|---:|---:|---|
| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **32.4%** | 49.6% | GAP (<35%) |
| **AWFY Micro Geomean (9)** | ≥ 50.0% | **39.9%** | 61.0% | FLOOR (35–50%) |
| **AWFY Macro Geomean (5)** | ≥ 50.0% | **18.8%** | 43.5% | GAP (<35%) |
| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **38.5%** | 39.0% | FLOOR (35–50%) |
| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **9.9%** (best: 72.4%) | 6.2% | GAP |
| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **7 / 19** (≥50%), **9 / 19** (≥35%) | 11 / 19 | — |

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
| `Bounce` | `awfy-micro` | **17.71** | 8.115 | 21.56 | **45.8%** | 2.18× | 121.7% | FLOOR (35–50%) |
| `List` | `awfy-micro` | **31.14** | 11.91 | 16.00 | **38.2%** | 2.62× | 51.4% | FLOOR (35–50%) |
| `Mandelbrot` | `awfy-micro` | **30.51** | 21.98 | 27.50 | **72.0%** | 1.39× | 90.1% | PASS (≥50%) |
| `NBody` | `awfy-micro` | **22.68** | 7.900 | 7.697 | **34.8%** | 2.87× | 33.9% | GAP (<35%) |
| `Permute` | `awfy-micro` | **23.30** | 16.88 | 15.53 | **72.4%** | 1.38× | 66.6% | PASS (≥50%) |
| `Queens` | `awfy-micro` | **16.62** | 8.830 | 21.57 | **53.1%** | 1.88× | 129.8% | PASS (≥50%) |
| `Sieve` | `awfy-micro` | **27.01** | 17.28 | 25.06 | **64.0%** | 1.56× | 92.8% | PASS (≥50%) |
| `Storage` | `awfy-micro` | **27.58** | 6.594 | 17.12 | **23.9%** | 4.18× | 62.1% | GAP (<35%) |
| `Towers` | `awfy-micro` | **18.55** | 1.834 | 4.235 | **9.9%** | 10.11× | 22.8% | GAP (<35%) |
| `CD` | `awfy-macro` | **33.10** | 6.864 | 18.89 | **20.7%** | 4.82× | 57.1% | GAP (<35%) |
| `DeltaBlue` | `awfy-macro` | **7.441** | 2.244 | 3.139 | **30.1%** | 3.32× | 42.2% | GAP (<35%) |
| `Havlak` | `awfy-macro` | **209.42** | 21.67 | 92.24 | **10.3%** | 9.67× | 44.0% | GAP (<35%) |
| `Json` | `awfy-macro` | **21.46** | 4.402 | 8.678 | **20.5%** | 4.88× | 40.4% | GAP (<35%) |
| `Richards` | `awfy-macro` | **183.23** | 32.44 | 64.22 | **17.7%** | 5.65× | 35.0% | GAP (<35%) |
| `SciMark_FFT` | `scimark2` | **14.96** | 8.701 | 10.51 | **58.1%** | 1.72× | 70.3% | PASS (≥50%) |
| `SciMark_SOR` | `scimark2` | **11.89** | 8.133 | 12.36 | **68.4%** | 1.46× | 104.0% | PASS (≥50%) |
| `SciMark_MonteCarlo` | `scimark2` | **10.47** | 1.468 | 23.50 | **14.0%** | 7.13× | 224.5% | GAP (<35%) |
| `SciMark_SparseMatMult` | `scimark2` | **8.640** | 4.941 | 5.895 | **57.2%** | 1.75× | 68.2% | PASS (≥50%) |
| `SciMark_LU` | `scimark2` | **10.74** | 2.844 | 8.999 | **26.5%** | 3.78× | 83.8% | GAP (<35%) |
| **Overall Geomean** | **All 19** | — | — | — | **32.4%** | 3.08× | 65.3% | **GAP (<35%)** |

### SciMark 2.0 Throughput (MFLOPS — higher is better)

| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |
|---|---:|---:|---:|---:|
| `SciMark_FFT` | **1,821.2** | 3,132.3 | 2,592.3 | **58.1%** |
| `SciMark_SOR` | **2,473.6** | 3,615.3 | 2,379.3 | **68.4%** |
| `SciMark_MonteCarlo` | **382.1** | 2,725.0 | 170.2 | **14.0%** |
| `SciMark_SparseMatMult` | **2,314.9** | 4,049.2 | 3,392.9 | **57.2%** |
| `SciMark_LU` | **3,102.2** | 11,719.8 | 3,704.1 | **26.5%** |

### Warmup Behavior & Time-to-Steady-State

![Warmup Curves](results/graphs/warmup_curves.svg)

| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |
|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | 589.25 | 17.70 | 6 | 2 | 4.0% | 4.8% |
| `List` | 41.66 | 14.10 | 2 | 2 | 2.9% | 3.6% |
| `Mandelbrot` | 31.75 | 30.62 | 1 | 3 | 1.4% | 0.7% |
| `NBody` | 37.82 | 12.91 | 2 | 2 | 3.7% | 0.8% |
| `Permute` | 29.34 | 23.26 | 2 | 2 | 0.9% | 1.0% |
| `Queens` | 22.35 | 12.38 | 2 | 2 | 1.9% | 0.7% |
| `Sieve` | 37.02 | 25.88 | 3 | 2 | 3.9% | 4.9% |
| `Storage` | 596.13 | 16.78 | 2 | 5 | 35.9% | 5.6% |
| `Towers` | 37.33 | 5.264 | 2 | 2 | 1.3% | 2.4% |
| `CD` | 763.69 | 37.23 | 2 | 7 | 8.6% | 10.5% |
| `DeltaBlue` | 1,180.4 | 29.36 | 8 | 8 | 71.6% | 11.5% |
| `Havlak` | 1,209.5 | 82.97 | 2 | 4 | 3.6% | 2.9% |
| `Json` | 196.56 | 14.51 | 3 | 5 | 5.8% | 12.3% |
| `Richards` | 782.67 | 48.06 | 2 | 2 | 0.9% | 1.9% |
| `SciMark_FFT` | 25.03 | 23.71 | 2 | 2 | 1.9% | 1.8% |
| `SciMark_SOR` | 13.10 | 14.51 | 1 | 3 | 1.3% | 2.9% |
| `SciMark_MonteCarlo` | 11.85 | 16.97 | 1 | 3 | 1.7% | 2.5% |
| `SciMark_SparseMatMult` | 9.476 | 9.782 | 1 | 3 | 1.6% | 2.6% |
| `SciMark_LU` | 13.76 | 16.04 | 2 | 4 | 2.6% | 5.2% |

### Whole-Process Peak RSS Memory (Native JIT)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |
|---|---:|---:|---:|---:|
| `Bounce` | **168.2 MiB** / 3 | 101.5 MiB | 97.9 MiB | 1.66× |
| `List` | **136.9 MiB** / 0 | 62.6 MiB | 59.5 MiB | 2.19× |
| `Mandelbrot` | **85.1 MiB** / 0 | 40.8 MiB | 38.1 MiB | 2.09× |
| `NBody` | **84.5 MiB** / 0 | 42.2 MiB | 38.2 MiB | 2.00× |
| `Permute` | **84.8 MiB** / 0 | 42.5 MiB | 39.0 MiB | 2.00× |
| `Queens` | **135.1 MiB** / 0 | 68.0 MiB | 64.0 MiB | 1.99× |
| `Sieve` | **149.4 MiB** / 9 | 168.7 MiB | 165.1 MiB | 0.89× |
| `Storage` | **355.8 MiB** / 39 | 195.6 MiB | 191.9 MiB | 1.82× |
| `Towers` | **84.9 MiB** / 0 | 42.2 MiB | 38.8 MiB | 2.01× |
| `CD` | **174.4 MiB** / 26 | 202.4 MiB | 193.1 MiB | 0.86× |
| `DeltaBlue` | **190.0 MiB** / 2 | 99.3 MiB | 92.9 MiB | 1.91× |
| `Havlak` | **392.4 MiB** / 57 | 210.7 MiB | 202.2 MiB | 1.86× |
| `Json` | **151.1 MiB** / 12 | 188.9 MiB | 166.9 MiB | 0.80× |
| `Richards` | **124.1 MiB** / 0 | 46.7 MiB | 41.6 MiB | 2.66× |
| `SciMark_FFT` | **88.0 MiB** / 0 | 42.1 MiB | 38.4 MiB | 2.09× |
| `SciMark_SOR` | **87.6 MiB** / 0 | 41.7 MiB | 38.2 MiB | 2.10× |
| `SciMark_MonteCarlo` | **87.4 MiB** / 0 | 41.8 MiB | 38.0 MiB | 2.09× |
| `SciMark_SparseMatMult` | **87.6 MiB** / 0 | 41.7 MiB | 38.2 MiB | 2.10× |
| `SciMark_LU` | **88.1 MiB** / 0 | 43.2 MiB | 38.5 MiB | 2.04× |
| **Suite Median** | **124.1 MiB** | 46.7 MiB | 41.6 MiB | 2.66× |

---

## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)

Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; never substituted for timing measurements).

| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Bounce` | 88 / 2528 | 472.7 | 2464.5 | 14,943 | 5,178 | 16,660 | 0 |
| `List` | 17 / 1449 | 44.3 | 218.0 | 1,094 | 430 | 1,570 | 0 |
| `Mandelbrot` | 10 / 1441 | 37.2 | 175.6 | 928 | 381 | 1,465 | 0 |
| `NBody` | 18 / 1454 | 51.6 | 254.3 | 1,046 | 489 | 1,651 | 0 |
| `Permute` | 12 / 1443 | 40.1 | 194.8 | 967 | 402 | 1,482 | 0 |
| `Queens` | 12 / 1443 | 39.9 | 195.0 | 938 | 402 | 1,466 | 0 |
| `Sieve` | 12 / 1448 | 36.2 | 179.3 | 967 | 406 | 1,487 | 0 |
| `Storage` | 86 / 2531 | 459.4 | 2456.8 | 15,335 | 5,191 | 16,862 | 0 |
| `Towers` | 16 / 1451 | 51.6 | 259.7 | 1,048 | 396 | 1,596 | 0 |
| `CD` | 156 / 2604 | 594.9 | 3168.5 | 21,587 | 6,824 | 21,280 | 0 |
| `DeltaBlue` | 223 / 2672 | 970.8 | 5092.2 | 28,972 | 8,125 | 26,478 | 0 |
| `Havlak` | 204 / 2668 | 849.9 | 4528.1 | 28,428 | 8,367 | 26,642 | 0 |
| `Json` | 46 / 1492 | 199.1 | 1018.7 | 1,906 | 486 | 2,303 | 0 |
| `Richards` | 116 / 2588 | 495.2 | 2650.3 | 18,330 | 5,948 | 19,256 | 0 |
| `SciMark_FFT` | 14 / 1463 | 54.9 | 258.0 | 677 | 388 | 1,753 | 1 |
| `SciMark_SOR` | 11 / 1463 | 55.8 | 267.1 | 930 | 406 | 1,816 | 1 |
| `SciMark_MonteCarlo` | 10 / 1459 | 54.0 | 261.9 | 1,017 | 486 | 1,839 | 1 |
| `SciMark_SparseMatMult` | 11 / 1463 | 53.8 | 266.1 | 932 | 407 | 1,816 | 1 |
| `SciMark_LU` | 15 / 1465 | 58.6 | 288.8 | 929 | 384 | 1,798 | 1 |

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode and scaled inner work counts.

![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)

![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)

| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |
|---|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | `awfy-micro` | **7.494** | 6.289 | 0.905 | 83.9% | 14.4% | **12.1%** |
| `List` | `awfy-micro` | **23.38** | 28.59 | 3.797 | 122.3% | 13.3% | **16.2%** |
| `Mandelbrot` | `awfy-micro` | **6.134** | 4.435 | 1.798 | 72.3% | 40.5% | **29.3%** |
| `NBody` | `awfy-micro` | **0.180** | 0.175 | 0.007 | 96.9% | 3.8% | **3.7%** |
| `Permute` | `awfy-micro` | **9.444** | 9.635 | 1.419 | 102.0% | 14.7% | **15.0%** |
| `Queens` | `awfy-micro` | **6.486** | 6.375 | 1.201 | 98.3% | 18.8% | **18.5%** |
| `Sieve` | `awfy-micro` | **5.371** | 3.745 | 1.070 | 69.7% | 28.6% | **19.9%** |
| `Storage` | `awfy-micro` | **166.15** | 91.96 | 3.209 | 55.3% | 3.5% | **1.9%** |
| `Towers` | `awfy-micro` | **25.02** | 28.37 | 3.853 | 113.4% | 13.6% | **15.4%** |
| `CD` | `awfy-macro` | **406.07** | 396.51 | 20.02 | 97.6% | 5.0% | **4.9%** |
| `DeltaBlue` | `awfy-macro` | **99.18** | 68.90 | 2.051 | 69.5% | 3.0% | **2.1%** |
| `Havlak` | `awfy-macro` | **67,058.8** | 29,567.1 | 865.04 | 44.1% | 2.9% | **1.3%** |
| `Json` | `awfy-macro` | **177.24** | 171.24 | 12.65 | 96.6% | 7.4% | **7.1%** |
| `Richards` | `awfy-macro` | **166.66** | 173.84 | 14.64 | 104.3% | 8.4% | **8.8%** |
| `SciMark_FFT` | `scimark2` | **9.350** | 6.561 | 2.129 | 70.2% | 32.4% | **22.8%** |
| `SciMark_SOR` | `scimark2` | **4.679** | 3.032 | 0.952 | 64.8% | 31.4% | **20.4%** |
| `SciMark_MonteCarlo` | `scimark2` | **50.30** | 52.28 | 1.633 | 103.9% | 3.1% | **3.2%** |
| `SciMark_SparseMatMult` | `scimark2` | **5.144** | 3.627 | 1.215 | 70.5% | 33.5% | **23.6%** |
| `SciMark_LU` | `scimark2` | **15.03** | 10.60 | 3.312 | 70.5% | 31.2% | **22.0%** |
| **Overall Geomean** | **All 19** | — | — | — | **81.8%** | **11.3%** | **9.2%** |

### Whole-Process Peak RSS Memory (WASI & Interpreter)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Runtime | Median Peak RSS (MiB) |
|---|---:|
| **Ristretto WASI (`wasm32-wasip3`)** | **104.9 MiB** |
| **Ristretto Native (Interp)** | **68.2 MiB** |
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
