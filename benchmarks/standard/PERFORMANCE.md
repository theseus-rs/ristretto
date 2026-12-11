# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)

Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — **Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 `-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).

All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)

| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |
|---|---:|---:|---:|---|
| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **20.6%** | 49.6% | GAP (<35%) |
| **AWFY Micro Geomean (9)** | ≥ 50.0% | **24.8%** | 61.3% | GAP (<35%) |
| **AWFY Macro Geomean (5)** | ≥ 50.0% | **11.2%** | 42.8% | GAP (<35%) |
| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **27.4%** | 39.2% | GAP (<35%) |
| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **5.6%** (best: 73.5%) | 6.2% | GAP |
| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **3 / 19** (≥50%), **7 / 19** (≥35%) | 9 / 19 | — |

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
| `Bounce` | `awfy-micro` | **40.47** | 8.136 | 21.66 | **20.1%** | 4.97× | 53.5% | GAP (<35%) |
| `List` | `awfy-micro` | **69.06** | 12.04 | 16.10 | **17.4%** | 5.74× | 23.3% | GAP (<35%) |
| `Mandelbrot` | `awfy-micro` | **30.59** | 22.48 | 27.52 | **73.5%** | 1.36× | 90.0% | PASS (≥50%) |
| `NBody` | `awfy-micro` | **42.50** | 7.930 | 7.762 | **18.7%** | 5.36× | 18.3% | GAP (<35%) |
| `Permute` | `awfy-micro` | **45.91** | 16.90 | 15.50 | **36.8%** | 2.72× | 33.8% | FLOOR (35–50%) |
| `Queens` | `awfy-micro` | **23.96** | 8.850 | 21.46 | **36.9%** | 2.71× | 89.6% | FLOOR (35–50%) |
| `Sieve` | `awfy-micro` | **37.95** | 17.24 | 25.51 | **45.4%** | 2.20× | 67.2% | FLOOR (35–50%) |
| `Storage` | `awfy-micro` | **32.24** | 6.829 | 17.46 | **21.2%** | 4.72× | 54.2% | GAP (<35%) |
| `Towers` | `awfy-micro` | **33.00** | 1.840 | 4.169 | **5.6%** | 17.93× | 12.6% | GAP (<35%) |
| `CD` | `awfy-macro` | **60.37** | 7.137 | 18.96 | **11.8%** | 8.46× | 31.4% | GAP (<35%) |
| `DeltaBlue` | `awfy-macro` | **11.44** | 2.169 | 3.142 | **19.0%** | 5.27× | 27.5% | GAP (<35%) |
| `Havlak` | `awfy-macro` | **309.98** | 21.85 | 97.46 | **7.0%** | 14.19× | 31.4% | GAP (<35%) |
| `Json` | `awfy-macro` | **50.15** | 4.338 | 8.714 | **8.7%** | 11.56× | 17.4% | GAP (<35%) |
| `Richards` | `awfy-macro` | **249.70** | 32.24 | 65.13 | **12.9%** | 7.75× | 26.1% | GAP (<35%) |
| `SciMark_FFT` | `scimark2` | **14.45** | 8.566 | 10.46 | **59.3%** | 1.69× | 72.4% | PASS (≥50%) |
| `SciMark_SOR` | `scimark2` | **13.60** | 8.086 | 12.38 | **59.5%** | 1.68× | 91.0% | PASS (≥50%) |
| `SciMark_MonteCarlo` | `scimark2` | **25.48** | 1.474 | 23.59 | **5.8%** | 17.29× | 92.6% | GAP (<35%) |
| `SciMark_SparseMatMult` | `scimark2` | **14.34** | 5.070 | 5.917 | **35.4%** | 2.83× | 41.3% | FLOOR (35–50%) |
| `SciMark_LU` | `scimark2` | **14.29** | 3.056 | 9.405 | **21.4%** | 4.68× | 65.8% | GAP (<35%) |
| **Overall Geomean** | **All 19** | — | — | — | **20.6%** | 4.84× | 41.6% | **GAP (<35%)** |

### SciMark 2.0 Throughput (MFLOPS — higher is better)

| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |
|---|---:|---:|---:|---:|
| `SciMark_FFT` | **1,886.5** | 3,181.4 | 2,604.9 | **59.3%** |
| `SciMark_SOR` | **2,161.8** | 3,636.1 | 2,374.7 | **59.5%** |
| `SciMark_MonteCarlo` | **157.0** | 2,714.4 | 169.6 | **5.8%** |
| `SciMark_SparseMatMult` | **1,394.5** | 3,944.5 | 3,380.0 | **35.4%** |
| `SciMark_LU` | **2,332.2** | 10,908.6 | 3,544.3 | **21.4%** |

### Warmup Behavior & Time-to-Steady-State

![Warmup Curves](results/graphs/warmup_curves.svg)

| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |
|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | 892.18 | 18.05 | 2 | 2 | 1.7% | 2.3% |
| `List` | 76.44 | 14.54 | 1 | 2 | 1.7% | 2.9% |
| `Mandelbrot` | 31.10 | 30.68 | 1 | 3 | 3.0% | 2.5% |
| `NBody` | 54.82 | 12.74 | 2 | 2 | 2.8% | 1.6% |
| `Permute` | 51.39 | 21.52 | 1 | 2 | 0.9% | 1.8% |
| `Queens` | 29.93 | 12.48 | 2 | 2 | 1.7% | 1.3% |
| `Sieve` | 49.83 | 23.95 | 3 | 2 | 2.6% | 5.1% |
| `Storage` | 905.55 | 16.76 | 2 | 5 | 20.5% | 7.4% |
| `Towers` | 44.76 | 5.293 | 2 | 2 | 2.0% | 1.3% |
| `CD` | 1,218.3 | 37.25 | 2 | 3 | 6.2% | 9.8% |
| `DeltaBlue` | 1,281.3 | 29.61 | 8 | 13 | 44.9% | 14.8% |
| `Havlak` | 1,612.1 | 84.20 | 2 | 3 | 4.5% | 3.4% |
| `Json` | 240.50 | 14.56 | 3 | 5 | 2.1% | 12.2% |
| `Richards` | 1,278.6 | 46.48 | 2 | 2 | 0.7% | 1.4% |
| `SciMark_FFT` | 22.25 | 26.21 | 2 | 2 | 1.4% | 1.3% |
| `SciMark_SOR` | 14.36 | 14.49 | 1 | 3 | 1.8% | 1.6% |
| `SciMark_MonteCarlo` | 28.08 | 16.91 | 1 | 3 | 1.5% | 2.7% |
| `SciMark_SparseMatMult` | 15.46 | 12.80 | 1 | 4 | 3.8% | 3.1% |
| `SciMark_LU` | 16.48 | 15.76 | 2 | 4 | 2.8% | 2.1% |

### Whole-Process Peak RSS Memory (Native JIT)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |
|---|---:|---:|---:|---:|
| `Bounce` | **166.8 MiB** / 3 | 101.6 MiB | 98.0 MiB | 1.64× |
| `List` | **132.1 MiB** / 0 | 62.8 MiB | 59.6 MiB | 2.10× |
| `Mandelbrot` | **83.1 MiB** / 0 | 40.8 MiB | 38.1 MiB | 2.04× |
| `NBody` | **83.3 MiB** / 0 | 42.3 MiB | 38.4 MiB | 1.97× |
| `Permute` | **83.3 MiB** / 0 | 42.3 MiB | 39.1 MiB | 1.97× |
| `Queens` | **130.4 MiB** / 0 | 68.1 MiB | 64.0 MiB | 1.91× |
| `Sieve` | **147.4 MiB** / 9 | 168.8 MiB | 165.2 MiB | 0.87× |
| `Storage` | **170.5 MiB** / 47 | 195.6 MiB | 192.1 MiB | 0.87× |
| `Towers` | **83.3 MiB** / 0 | 42.5 MiB | 38.9 MiB | 1.96× |
| `CD` | **172.8 MiB** / 33 | 202.5 MiB | 193.1 MiB | 0.85× |
| `DeltaBlue` | **170.0 MiB** / 2 | 96.8 MiB | 93.3 MiB | 1.76× |
| `Havlak` | **390.3 MiB** / 69 | 210.9 MiB | 202.3 MiB | 1.85× |
| `Json` | **149.3 MiB** / 12 | 189.9 MiB | 167.0 MiB | 0.79× |
| `Richards` | **131.1 MiB** / 0 | 46.9 MiB | 41.7 MiB | 2.80× |
| `SciMark_FFT` | **97.3 MiB** / 0 | 42.2 MiB | 38.3 MiB | 2.31× |
| `SciMark_SOR` | **97.0 MiB** / 0 | 41.8 MiB | 38.3 MiB | 2.32× |
| `SciMark_MonteCarlo` | **97.2 MiB** / 0 | 42.1 MiB | 38.0 MiB | 2.31× |
| `SciMark_SparseMatMult` | **97.3 MiB** / 0 | 41.9 MiB | 38.2 MiB | 2.32× |
| `SciMark_LU` | **97.4 MiB** / 0 | 43.6 MiB | 38.5 MiB | 2.24× |
| **Suite Median** | **130.4 MiB** | 46.9 MiB | 41.7 MiB | 2.78× |

---

## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)

Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; never substituted for timing measurements).

| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Bounce` | 499 / 2514 | 868.9 | 4533.5 | 15,352 | 3,287 | 12,577 | 0 |
| `List` | 99 / 1444 | 108.3 | 565.0 | 837 | 423 | 1,573 | 0 |
| `Mandelbrot` | 91 / 1436 | 105.3 | 540.8 | 682 | 387 | 1,468 | 0 |
| `NBody` | 105 / 1449 | 114.4 | 594.0 | 767 | 480 | 1,618 | 0 |
| `Permute` | 94 / 1438 | 107.6 | 543.5 | 702 | 408 | 1,483 | 0 |
| `Queens` | 99 / 1442 | 107.1 | 549.5 | 678 | 408 | 1,542 | 0 |
| `Sieve` | 95 / 1443 | 110.1 | 534.0 | 703 | 412 | 1,503 | 0 |
| `Storage` | 498 / 2516 | 850.5 | 4509.7 | 14,051 | 3,290 | 12,578 | 0 |
| `Towers` | 101 / 1446 | 115.4 | 582.7 | 772 | 402 | 1,603 | 0 |
| `CD` | 661 / 2597 | 1182.3 | 6077.0 | 17,983 | 4,374 | 15,454 | 0 |
| `DeltaBlue` | 782 / 2655 | 1267.8 | 6740.2 | 50,932 | 5,162 | 17,536 | 0 |
| `Havlak` | 771 / 2653 | 1280.2 | 6884.9 | 20,707 | 5,298 | 17,338 | 0 |
| `Json` | 128 / 1484 | 283.0 | 1470.7 | 1,403 | 431 | 2,024 | 0 |
| `Richards` | 616 / 2573 | 1001.3 | 5361.8 | 16,172 | 3,700 | 14,534 | 0 |
| `SciMark_FFT` | 119 / 1463 | 212.2 | 1077.8 | 1,033 | 415 | 1,851 | 1 |
| `SciMark_SOR` | 115 / 1460 | 202.4 | 1031.0 | 1,012 | 417 | 1,828 | 1 |
| `SciMark_MonteCarlo` | 113 / 1456 | 206.2 | 1037.6 | 1,023 | 499 | 1,809 | 1 |
| `SciMark_SparseMatMult` | 115 / 1460 | 206.3 | 1030.2 | 1,010 | 438 | 1,833 | 1 |
| `SciMark_LU` | 116 / 1458 | 208.2 | 1039.5 | 1,001 | 394 | 1,825 | 1 |

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode and scaled inner work counts.

![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)

![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)

| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |
|---|---|---:|---:|---:|---:|---:|---:|
| `Bounce` | `awfy-micro` | **25.12** | 14.12 | 0.895 | 56.2% | 6.3% | **3.6%** |
| `List` | `awfy-micro` | **87.99** | 65.40 | 3.902 | 74.3% | 6.0% | **4.4%** |
| `Mandelbrot` | `awfy-micro` | **28.35** | 11.37 | 1.745 | 40.1% | 15.3% | **6.2%** |
| `NBody` | `awfy-micro` | **0.866** | 0.438 | 0.007 | 50.5% | 1.5% | **0.77%** |
| `Permute` | `awfy-micro` | **33.65** | 22.97 | 1.432 | 68.2% | 6.2% | **4.3%** |
| `Queens` | `awfy-micro` | **23.75** | 14.27 | 1.205 | 60.1% | 8.4% | **5.1%** |
| `Sieve` | `awfy-micro` | **26.62** | 9.335 | 1.076 | 35.1% | 11.5% | **4.0%** |
| `Storage` | `awfy-micro` | **168.93** | 77.78 | 3.244 | 46.0% | 4.2% | **1.9%** |
| `Towers` | `awfy-micro` | **84.45** | 62.85 | 3.814 | 74.4% | 6.1% | **4.5%** |
| `CD` | `awfy-macro` | **742.80** | 558.98 | 20.05 | 75.3% | 3.6% | **2.7%** |
| `DeltaBlue` | `awfy-macro` | **118.22** | 78.85 | 2.014 | 66.7% | 2.5% | **1.7%** |
| `Havlak` | `awfy-macro` | **78,114.6** | 33,052.1 | 868.79 | 42.3% | 2.6% | **1.1%** |
| `Json` | `awfy-macro` | **366.99** | 273.01 | 12.88 | 74.4% | 4.7% | **3.5%** |
| `Richards` | `awfy-macro` | **317.91** | 272.81 | 15.04 | 85.8% | 5.5% | **4.7%** |
| `SciMark_FFT` | `scimark2` | **49.90** | 16.67 | 2.139 | 33.4% | 12.8% | **4.3%** |
| `SciMark_SOR` | `scimark2` | **16.66** | 6.510 | 0.950 | 39.1% | 14.6% | **5.7%** |
| `SciMark_MonteCarlo` | `scimark2` | **73.21** | 62.10 | 1.652 | 84.8% | 2.7% | **2.3%** |
| `SciMark_SparseMatMult` | `scimark2` | **22.35** | 8.331 | 1.212 | 37.3% | 14.6% | **5.4%** |
| `SciMark_LU` | `scimark2` | **59.80** | 27.22 | 3.290 | 45.5% | 12.1% | **5.5%** |
| **Overall Geomean** | **All 19** | — | — | — | **54.7%** | **6.1%** | **3.3%** |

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
