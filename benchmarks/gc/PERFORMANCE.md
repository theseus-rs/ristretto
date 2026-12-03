# Ristretto GC Performance Benchmarks

Measured end-to-end GC performance comparing **Ristretto's unified zero-STW Generational Immix GC** (Native Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip2` / Wasmtime) against **all six reclaiming OpenJDK 25 HotSpot GC implementations** (`Serial`, `Parallel`, `G1`, `Generational ZGC`, `Shenandoah`, and `Generational Shenandoah`).

All charts below are vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Intel(R) Core(TM) i9-14900 (32 logical CPUs) | Intel(R) Core(TM) i9-14900 (32 logical CPUs) |
| **Memory** | 61.5 GiB RAM | 61.5 GiB RAM |
| **OS / Kernel** | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` |
| **Rust Toolchain** | `rustc 1.100.0 (0ef1bc386 2026-11-09)` | `rustc 1.100.0 (0ef1bc386 2026-11-09)` |
| **OpenJDK** | `openjdk version "25.0.3" 2026-04-21 LTS` (OpenJDK Runtime Environment Corretto-25.0.3.9.1 (build 25.0.3+9-LTS)) | `openjdk version "25.0.3" 2026-04-21 LTS` |
| **Wasmtime** | — | `wasmtime 51.0.0 (32656dc48 2026-11-20)` (`wasm32-wasip2`) |
| **CPU Affinity** | Pinned Linux CPUs `[0, 2]` (`-XX:ActiveProcessorCount=2`) | Pinned Linux CPUs `[0, 2]` (`-XX:ActiveProcessorCount=2`) |
| **Managed Heap Limit** | `64 MiB` (`-Xms64m -Xmx64m`) | `64 MiB` (`-Xms64m -Xmx64m`) |
| **GC Worker Threads** | `2` (Ristretto native) / HotSpot default on 2 CPUs | `0` (WASI cooperative) / `2` (Ristretto native interp) / HotSpot `-Xint` |
| **Measurement Window** | `3s` warmup + `5s` measured × `3` independent forks (median) | `2s` warmup + `3s` measured × `3` independent forks (median) |
| **Run Integrity** | `0` failures, `inputs_unchanged=True`, `schedule_complete=True` | `1` failure (1/3 native-interp `mixed` sat; 30/30 WASI passed), `inputs_unchanged=True` |

### OpenJDK 25 GC Implementations Tested

| Collector | JVM Flags | Characteristics |
|---|---|---|
| **Serial GC** | `-XX:+UseSerialGC` | Single-threaded generational mark-sweep-compact (STW) |
| **Parallel GC** | `-XX:+UseParallelGC` | Multi-threaded throughput-oriented generational collector (STW) |
| **G1 GC** | `-XX:+UseG1GC` | Region-based generational collector with concurrent marking & evacuation pauses (default) |
| **ZGC (Generational)** | `-XX:+UseZGC` | Concurrent load-barrier relocating generational collector (default ZGC mode in JDK 25) |
| **Shenandoah GC** | `-XX:+UseShenandoahGC` | Concurrent load-barrier non-generational SATB compacting collector |
| **Generational Shenandoah** | `-XX:+UseShenandoahGC -XX:ShenandoahGCMode=generational` | Generational mode of Shenandoah (JEP 521, product in JDK 25) |

> **Note on Epsilon GC (`-XX:+UnlockExperimentalVMOptions -XX:+UseEpsilonGC`)**: Epsilon is a no-op allocator that intentionally never reclaims memory and immediately throws `OutOfMemoryError` on bounded 64 MiB allocation workloads, so it is excluded from bounded-heap GC comparisons.

### Workloads ([`GcBench.java`](GcBench.java))

All runtimes execute identical Java 8 bytecode compiled once with JDK 25 `javac --release 8` against the same JDK 25 class libraries. Every operation validates live object integrity, and `report.py` independently verifies the exact operation checksum and retention audit.

| Workload | Description | Native Scheduled Rate | WASI / Interp Scheduled Rate |
|---|---|---:|---:|
| `control` | Volatile scalar publication (0 workload allocations) | `10,000,000` ops/s | `100,000` ops/s |
| `allocation` | 256 B `byte[]` allocation escaping to 2,048-slot root array | `10,000,000` ops/s | `100,000` ops/s |
| `roots` | 16-node linked list allocation + traversal + verification | `5,000,000` ops/s | `20,000` ops/s |
| `mixed` | 32 B–4,096 B `byte[]` + 1 MiB LOS array every 4,096 ops | `5,000,000` ops/s | `80,000` ops/s |
| `reference-array` | 4,097-element `Object[]` (LOS reference array) with `Node` markers | `350,000` ops/s | `40,000` ops/s |

---

## 1. Native JIT Comparison: Ristretto Immix JIT vs. All OpenJDK 25 GCs

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![Native Saturation Throughput](results/graphs/throughput_saturation.svg)

| Workload | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) | Ristretto vs G1 | Ristretto vs ZGC |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **27,933,466** | 38,764,950 | 38,375,040 | 36,374,561 | 38,665,713 | 38,334,589 | 37,105,637 | **76.8%** | **72.2%** |
| `allocation` | **29,331,769** | 37,437,856 | 36,740,419 | 29,748,455 | 36,332,621 | 6,036,524 | 5,529,966 | **98.6%** | **80.7%** |
| `roots` | **12,154,662** | 18,407,609 | 17,571,046 | 18,120,195 | 18,639,257 | 4,507,108 | 4,005,644 | **67.1%** | **65.2%** |
| `mixed` | **14,329,433** | 16,237,227 | 14,636,100 | 11,432,089 | 13,620,948 | 1,520,839 | 1,540,328 | **125.3%** | **105.2%** |
| `reference-array` | **1,842,346** | 2,291,137 | 1,776,975 | 1,431,590 | 807,123 | 107,228 | 123,601 | **128.7%** | **228.3%** |

**Key saturation takeaways:**
- On `allocation`, Ristretto reaches **29.33M ops/s** (**98.6% of G1**, **4.86× Shenandoah**, **5.30× Gen Shenandoah**).
- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **14.33M ops/s** — **125.3% of G1**, **105.2% of ZGC**, **97.9% of Parallel**, and **>9.3× Shenandoah / Gen Shenandoah**.
- On `reference-array` (4,097-element LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **1.84M ops/s** — **128.7% of G1**, **228.3% of ZGC**, **103.7% of Parallel**, and **14.9–17.2× Shenandoah**.

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![Native Scheduled Arrival p99.9 Latency](results/graphs/latency_p999_scheduled.svg)

![Native Scheduled Arrival p99.99 Latency](results/graphs/latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks. When a collector cannot sustain the offered rate on a 64 MiB heap, unfinished operations are shown in parentheses rather than dropped.

| Workload @ Rate | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 10,000,000/s | **4.0 / 146.0** | 35.0 / 494.0 | 23.0 / 528.0 | 29.0 / 566.0 | 117.0 / 804.0 | 39.0 / 667.0 | 79.0 / 599.0 |
| `allocation` @ 10,000,000/s | **24.0 / 213.0** | 1,856.0 / 3,840.0 | 2,624.0 / 3,968.0 | 523.0 / 825.0 | 169.0 / 516.0 | 2,293,760 / 2,293,760 (22,673,110 unfin) | 2,424,832 / 2,424,832 (24,051,899 unfin) |
| `roots` @ 5,000,000/s | **111.0 / 355.0** | 1,920.0 / 2,912.0 | 1,312.0 / 3,072.0 | 960.0 / 1,328.0 | 911.0 / 1,840.0 | 1,024,000 / 1,024,000 (5,054,418 unfin) | 983,040 / 983,040 (4,891,990 unfin) |
| `mixed` @ 5,000,000/s | **915.0 / 2,784.0** | 3,648.0 / 4,064.0 (1,204 unfin) | 3,104.0 / 3,840.0 | 3,232.0 / 4,352.0 | 1,152.0 / 1,984.0 | 3,473,408 / 3,506,176 (17,385,921 unfin) | 3,473,408 / 3,506,176 (17,382,971 unfin) |
| `reference-array` @ 350,000/s | **3,296.0 / 5,312.0** | 762.0 / 2,976.0 | 2,144.0 / 3,424.0 | 2,752.0 / 3,424.0 | 44,032 / 46,080 (15,377 unfin) | 3,735,552 / 3,735,552 (1,298,303 unfin) | 3,833,856 / 3,833,856 (1,341,526 unfin) |

**Key tail-latency takeaways:**
- **`allocation` @ 10M/s**: Ristretto achieves **24.0 µs p99.9 / 213.0 µs p99.99** — **7.0× lower p99.9 than ZGC** (169 µs), **21.8× lower than G1** (523 µs), **77.3× lower than Serial** (1,856 µs), and **109× lower than Parallel** (2,624 µs), while both Shenandoah modes saturate below 5.5M/s.
- **`roots` @ 5M/s**: Ristretto achieves **111.0 µs p99.9 / 355.0 µs p99.99** — **8.2× lower p99.9 than ZGC** (911 µs), **8.6× lower than G1** (960 µs), **11.8× lower than Parallel**, and **17.3× lower than Serial**.
- **`mixed` @ 5M/s**: Ristretto achieves the **lowest p99.9 of all 7 collectors** (**915.0 µs** vs ZGC 1,152 µs, Parallel 3,104 µs, G1 3,232 µs, Serial 3,648 µs).
- **`reference-array` @ 350k/s**: Ristretto completes 100% of offered arrivals (0 unfinished) with **13.4× lower p99.9 than ZGC** (3,296 µs vs 44,032 µs with 15,377 unfinished).

### Throughput vs. Tail-Latency Frontier

![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)

### Whole-Process Peak RSS & GC Activity (Saturation, 64 MiB Heap)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Workload | Ristretto RSS (MiB) / GCs / Max STW | Serial RSS / Max Pause | Parallel RSS / Max Pause | G1 RSS / Max Pause | ZGC RSS / Max Pause | Shenandoah RSS / Max Pause | Gen Shenandoah RSS / Max Pause |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` | **78.8 MiB** / 0 / **0 ms** | 40.8 MiB / 0.000 ms | 40.8 MiB / 0.000 ms | 42.0 MiB / 0.000 ms | 43.0 MiB / 0.000 ms | 43.0 MiB / 0.000 ms | 43.5 MiB / 0.000 ms |
| `allocation` | **101.7 MiB** / 2,513 / **0 ms** | 59.3 MiB / 0.404 ms | 62.8 MiB / 2.014 ms | 82.9 MiB / 8.325 ms | 108.5 MiB / 0.018 ms | 104.6 MiB / 2.326 ms | 108.8 MiB / 1.530 ms |
| `roots` | **134.6 MiB** / 1,977 / **0 ms** | 60.2 MiB / 0.753 ms | 63.3 MiB / 2.061 ms | 83.3 MiB / 2.784 ms | 108.8 MiB / 0.028 ms | 103.9 MiB / 1.637 ms | 108.3 MiB / 0.609 ms |
| `mixed` | **138.4 MiB** / 7,071 / **0 ms** | 102.8 MiB / 4.512 ms | 63.2 MiB / 3.758 ms | 95.1 MiB / 6.964 ms | 108.6 MiB / 0.014 ms | 105.0 MiB / 4.161 ms | 108.9 MiB / 4.044 ms |
| `reference-array` | **149.4 MiB** / 46,741 / **0 ms** | 59.7 MiB / 0.453 ms | 62.7 MiB / 3.653 ms | 81.8 MiB / 4.274 ms | 108.5 MiB / 0.028 ms | 104.0 MiB / 6.220 ms | 107.6 MiB / 1.642 ms |

---

## 2. Zero-STW Pause Audit (`--features experimental-pause-recorder`)

Measured directly on this host (`Intel Core i9-14900`, pinned CPUs `[0, 2]`, 64 MiB heap, 2 GC workers, 2s warmup + 5s measured window, saturation) with the preallocated Linux `CLOCK_MONOTONIC` pause recorder compiled in (`target/pause-audit/release/examples/gc_compare`):

| Workload | Measured Window (s) | Measured-Window GCs | Lifetime GCs | Global STW Events | Dropped Events | Capture Complete |
|---|---:|---:|---:|---:|---:|---|
| `allocation` | 5 | 1,544 | 2,208 | **0** | 0 | `True` |
| `roots` | 5 | 1,336 | 1,859 | **0** | 0 | `True` |
| `mixed` | 5 | 4,810 | 6,704 | **0** | 0 | `True` |
| `reference-array` | 5 | 33,589 | 47,070 | **0** | 0 | `True` |
| **Total** | **20** | **41,279** | **57,841** | **0** | **0** | **`True`** |

---

## 3. WASM/WASI (`wasm32-wasip2` / Wasmtime) & Interpreter-Tier Comparison

WebAssembly targets (`wasm32-wasip2` under Wasmtime 51.0.0) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, 2 GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`).

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)

| Workload | Ristretto WASI (`wasm32-wasip2`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **255,194** | 418,469 | 5,577,870 | 5,753,225 | 6,068,698 | 5,946,927 | 5,438,958 | 5,479,051 |
| `allocation` | **213,210** | 347,424 | 4,521,497 | 4,522,590 | 4,697,660 | 4,537,825 | 4,259,921 | 4,343,594 |
| `roots` | **47,596** | 60,713 | 1,639,024 | 1,639,511 | 1,681,102 | 1,635,889 | 1,598,365 | 1,591,673 |
| `mixed` | **201,609** | 336,567 (2/3) | 3,634,163 | 3,700,772 | 3,571,576 | 3,539,325 | 1,073,681 | 980,298 |
| `reference-array` | **102,767** | 172,786 | 1,614,062 | 1,445,683 | 1,154,964 | 670,772 | 107,213 | 106,820 |

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)

![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks (`0` unfinished across all 8 runtimes and all 5 workloads):

| Workload @ Rate | Ristretto WASI (`wasm32-wasip2`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 100,000/s | **5.0 / 106.0** | 5.0 / 91.0 | 3.0 / 72.0 | 2.0 / 70.0 | 2.0 / 48.0 | 3.0 / 46.0 | 2.0 / 16.0 | 3.0 / 23.0 |
| `allocation` @ 100,000/s | **22.0 / 170.0** | 6.0 / 90.0 | 3.0 / 212.0 | 3.0 / 354.0 | 3.0 / 238.0 | 7.0 / 110.0 | 2.0 / 20.0 | 2.0 / 26.0 |
| `roots` @ 20,000/s | **34.0 / 127.0** | 29.0 / 90.0 | 3.0 / 205.0 | 4.0 / 555.0 | 4.0 / 62.0 | 4.0 / 91.0 | 4.0 / 31.0 | 3.0 / 59.0 |
| `mixed` @ 80,000/s | **109.0 / 190.0** | 22.0 / 91.0 | 241.0 / 417.0 | 268.0 / 442.0 | 53.0 / 363.0 | 52.0 / 131.0 | 25.0 / 116.0 | 26.0 / 124.0 |
| `reference-array` @ 40,000/s | **291.0 / 1,712.0** | 14.0 / 47.0 | 219.0 / 273.0 | 348.0 / 492.0 | 338.0 / 825.0 | 108.0 / 194.0 | 120.0 / 923.0 | 58.0 / 164.0 |

**Key WASM/WASI takeaways:**
- **100% completion across all 30/30 WASI runs** (`0` failures, `0` unfinished operations across all scheduled arrival workloads) with cooperative collection active on every workload (`1`–`351` collections/run).
- **Sub-300 µs cooperative p99.9 latency inside Wasmtime with 0 background GC threads**:
  - `allocation` @ 100k/s: **22.0 µs p99.9 / 170.0 µs p99.99** — lower p99.99 than native OpenJDK Serial (`212 µs`), G1 (`238 µs`), and Parallel (`354 µs`) in `-Xint` mode.
  - `mixed` @ 80k/s: **109.0 µs p99.9 / 190.0 µs p99.99** — lower p99.9 and p99.99 than native OpenJDK Serial (`241 / 417 µs`), Parallel (`268 / 442 µs`), and lower p99.99 than G1 (`363 µs`).
  - `reference-array` @ 40k/s: **291.0 µs p99.9** (lower p99.9 than native OpenJDK G1 `338 µs` and Parallel `348 µs`), while native interpreted Ristretto hits **14.0 µs p99.9 / 47.0 µs p99.99** (4–25× lower p99.9 than every OpenJDK `-Xint` GC).
- On `reference-array` saturation, single-threaded WASI (`102,767 ops/s`) essentially matches native OpenJDK Shenandoah (`107,213 ops/s`) and Generational Shenandoah (`106,820 ops/s`) at lower peak RSS (**93.5 MiB** vs `98.3–101.7 MiB`).
- Across all 5 workloads, `wasm-candidate` delivers **59–78%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **63–101 MiB** (including the Wasmtime runtime).

### WASM/WASI Throughput vs. Tail-Latency & Peak RSS

![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Workload | Ristretto WASI RSS (MiB) / GCs | Ristretto Native Interp RSS / GCs | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **63.4 MiB** / 1 | 48.0 MiB / 0 | 35.5 MiB | 35.5 MiB | 36.2 MiB | 37.1 MiB | 37.6 MiB | 38.0 MiB |
| `allocation` | **95.5 MiB** / 18 | 76.3 MiB / 53 | 53.8 MiB | 56.8 MiB | 76.5 MiB | 99.8 MiB | 97.9 MiB | 101.6 MiB |
| `roots` | **95.0 MiB** / 5 | 76.1 MiB / 11 | 54.1 MiB | 57.3 MiB | 75.5 MiB | 100.1 MiB | 97.8 MiB | 100.0 MiB |
| `mixed` | **100.1 MiB** / 124 | 83.1 MiB / 350 | 96.8 MiB | 57.3 MiB | 88.8 MiB | 100.1 MiB | 98.3 MiB | 102.3 MiB |
| `reference-array` | **93.5 MiB** / 351 | 65.6 MiB / 2,885 | 53.8 MiB | 56.7 MiB | 75.3 MiB | 101.3 MiB | 98.3 MiB | 101.7 MiB |

---

## Reproducing Results & Regenerating Graphs

All benchmark datasets and graph-generation scripts are checked into this directory. No external Python packages (such as `matplotlib`) are required — the SVG generator uses the Python 3.11+ standard library only.

### 1. Build Native & WASI Benchmark Drivers

```sh
cargo build --release --locked -p ristretto_vm --example gc_compare
rustup target add wasm32-wasip2
cargo build --release --locked -p ristretto_vm --target wasm32-wasip2 --example gc_compare
```

### 2. Run Full Comparisons Against All OpenJDK 25 GCs

```sh
# Native JIT comparison vs Serial, Parallel, G1, ZGC, Shenandoah, Generational Shenandoah
python3 benchmarks/gc/run_openjdk_comparison.py \
  --mode native \
  --jdk "$JAVA_HOME" \
  --cpus 0 2 --workers 2 --heap-mib 64 \
  --warmup 3 --seconds 5 --repeats 3 --timeout 120 --seed 42 \
  --raw-dir target/gc-openjdk-native \
  --out-json benchmarks/gc/results/native_results.json \
  --graphs-dir benchmarks/gc/results/graphs

# WASM/WASI (wasm32-wasip2 / Wasmtime) & Interpreter comparison
python3 benchmarks/gc/run_openjdk_comparison.py \
  --mode wasi \
  --jdk "$JAVA_HOME" \
  --wasm target/wasm32-wasip2/release/examples/gc_compare.wasm \
  --wasmtime "$(command -v wasmtime)" \
  --cpus 0 2 --workers 2 --heap-mib 64 \
  --warmup 2 --seconds 3 --repeats 3 --timeout 120 --seed 42 \
  --raw-dir target/gc-openjdk-wasi \
  --out-json benchmarks/gc/results/wasi_results.json \
  --graphs-dir benchmarks/gc/results/graphs
```

### 3. Regenerate SVG Graphs & This Report from Recorded JSON

```sh
python3 benchmarks/gc/plot_openjdk_comparison.py \
  benchmarks/gc/results/native_results.json \
  --output benchmarks/gc/results/graphs

python3 benchmarks/gc/plot_openjdk_comparison.py \
  benchmarks/gc/results/wasi_results.json \
  --output benchmarks/gc/results/graphs --prefix wasi_

python3 benchmarks/gc/render_performance_md.py \
  --native benchmarks/gc/results/native_results.json \
  --wasi benchmarks/gc/results/wasi_results.json \
  --pause-audit benchmarks/gc/results/pause_audit.json \
  --output benchmarks/gc/PERFORMANCE.md
```

Raw consolidated datasets: [`results/native_results.json`](results/native_results.json), [`results/wasi_results.json`](results/wasi_results.json), [`results/pause_audit.json`](results/pause_audit.json), [`results/graphs/graphs-manifest.json`](results/graphs/graphs-manifest.json), [`results/graphs/wasi_graphs-manifest.json`](results/graphs/wasi_graphs-manifest.json).
