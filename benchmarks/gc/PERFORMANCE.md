# Ristretto GC Performance Benchmarks

Measured end-to-end GC performance comparing **Ristretto's unified Generational Immix GC** (Native Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **all six reclaiming OpenJDK 25 HotSpot GC implementations** (`Serial`, `Parallel`, `G1`, `Generational ZGC`, `Shenandoah`, and `Generational Shenandoah`).

Ristretto's collector has **no global stop-the-world (STW) rendezvous by design** (mutator threads never wait for all other mutators to stop simultaneously), but individual mutators still experience bounded per-thread stalls from thread-local handshake self-scans, proportional allocation assists, and `100%` occupancy `make_room` recovery. All tables below report Ristretto's actual observed mutator stalls (`service_max_us` and `pause-recorder` telemetry) alongside HotSpot GC pauses.

All charts below are vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Intel(R) Core(TM) i9-14900 (32 logical CPUs) | Intel(R) Core(TM) i9-14900 (32 logical CPUs) |
| **Memory** | 61.5 GiB RAM | 61.5 GiB RAM |
| **OS / Kernel** | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` |
| **Rust Toolchain** | `rustc 1.100.1 (20ddd0171 2026-11-25)` | `rustc 1.100.1 (20ddd0171 2026-11-25)` |
| **OpenJDK** | `openjdk version "25.0.5.1" 2026-11-17 LTS` (OpenJDK Runtime Environment Corretto-25.0.5.1.2 (build 25.0.5.1+2-LTS)) | `openjdk version "25.0.5.1" 2026-11-17 LTS` |
| **Wasmtime** | — | `wasmtime 51.0.0 (32656dc48 2026-11-20)` (`wasm32-wasip3`) |
| **CPU Affinity** | Pinned Linux CPUs `[0, 2]` (`-XX:ActiveProcessorCount=2`) | Pinned Linux CPUs `[0, 2]` (`-XX:ActiveProcessorCount=2`) |
| **Managed Heap Limit** | `64 MiB` (`-Xms64m -Xmx64m`) | `64 MiB` (`-Xms64m -Xmx64m`) |
| **GC Worker Threads** | `2` (Ristretto native) / HotSpot default on 2 CPUs | `0` (WASI cooperative) / `2` (Ristretto native interp) / HotSpot `-Xint` |
| **Measurement Window** | `3s` warmup + `5s` measured × `3` independent forks (median) | `2s` warmup + `3s` measured × `3` independent forks (median) |
| **Run Integrity** | `0` failures, `inputs_unchanged=True`, `schedule_complete=True` | `0` failures (30/30 WASI passed), `inputs_unchanged=True`, `schedule_complete=True` |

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
| `reference-array` | 4,097-element `Object[]` (LOS reference array, 2 sparse `Node` markers) | `350,000` ops/s | `40,000` ops/s |
| `multi-thread` *(stress)* | 4 concurrent mutators (main + 3 helpers) mutating local/shared `Node` graphs & `byte[]` | `1,000,000` ops/s | *(native multi-thread only)* |
| `fragmentation` *(stress)* | ~20.5 MiB (~32% of 64 MiB heap) sparse old-gen survivors + churn + dense `Object[4097]` | `250,000` ops/s | `10,000` ops/s |

### Methodology Caveats & Tradeoffs

- **Single-threaded mutator & low live-set ratio in the core 4 allocating workloads**: `allocation`, `roots`, `mixed`, and `reference-array` execute a single mutator thread and retain `<7%` of the 64 MiB heap (`~0.5 MiB` on `allocation`, `~1 MiB` on `roots`, up to `~4 MiB` on `mixed`/`reference-array`). These workloads primarily stress nursery allocation, write barriers, and young-generation reclamation rather than multi-thread coordination or old-generation compaction. `GcBench.java` also includes `multi-thread` (4 concurrent mutators) and `fragmentation` (`~20.5 MiB` / `~32%` live set with sparse old-gen survivors and densely written arrays) to stress those regimes explicitly (see Section 2).
- **Sparse `reference-array` favors selective card-tracked re-zeroing**: `reference-array` writes only 2 of 4,097 slots (`values[0]` and `values[4096]`), which specifically rewards Ristretto's card-tracked selective re-zeroing of recycled 64 KiB LOS blocks. Dense reference-array writes across all cards (exercised by `fragmentation`) pay full zeroing cost.
- **`2×` heap commit / higher peak RSS tradeoff**: Ristretto's non-compacting Immix `Arena` reserves `2× max_heap_bytes` of virtual address space and retains up to `2× max_heap_bytes` of initialized blocks before `madvise` decommit to avoid repeated OS page faults during rapid block recycling. On a 64 MiB heap, this yields `108.1–132.5 MiB` whole-process peak RSS on allocating workloads (`1.30–1.63×` OpenJDK G1's `81.1–94.6 MiB`, and `1.00–1.22×` ZGC's `108.5–109.0 MiB`).
- **Pause metric comparability**: HotSpot's `-Xlog:gc*` logs **GC-phase global STW pauses** (which halt all mutators globally, omitting safepoint rendezvous time). Ristretto has **no global STW rendezvous by design**, so comparing HotSpot STW logs against a hardcoded `0 ms` for Ristretto would be misleading; instead, Section 1 reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us`)** and Section 2 reports per-kind mutator stalls from `--features pause-recorder`.

---

## 1. Native JIT Comparison: Ristretto Immix JIT vs. All OpenJDK 25 GCs

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![Native Saturation Throughput](results/graphs/throughput_saturation.svg)

| Workload | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) | Ristretto vs G1 | Ristretto vs ZGC |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **23,510,335** | 38,493,767 | 38,753,795 | 38,721,794 | 38,763,043 | 38,849,266 | 38,472,706 | **60.7%** | **60.7%** |
| `allocation` | **23,995,223** | 35,514,142 | 34,414,957 | 28,585,799 | 32,797,287 | 7,593,760 | 4,976,314 | **83.9%** | **73.2%** |
| `roots` | **7,849,603** | 17,551,353 | 17,632,221 | 17,862,463 | 17,508,121 | 5,899,256 | 4,570,726 | **43.9%** | **44.8%** |
| `mixed` | **13,907,205** | 16,364,804 | 15,431,124 | 12,017,975 | 13,384,904 | 1,811,944 | 1,063,247 | **115.7%** | **103.9%** |
| `reference-array` | **732,514** | 2,275,039 | 1,852,719 | 1,346,400 | 729,675 | 149,125 | 92,633 | **54.4%** | **100.4%** |

**Key saturation takeaways:**
- On `allocation`, Ristretto reaches **24.00M ops/s** (**83.9% of G1**, **73.2% of ZGC**, **3.16× Shenandoah**, **4.82× Gen Shenandoah**).
- On `roots` (16-node linked-list allocation + traversal with JIT write-barrier elision), Ristretto reaches **7.85M ops/s** (**43.9% of G1**, **44.8% of ZGC**, **1.33× Shenandoah**, **1.72× Gen Shenandoah**).
- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **13.91M ops/s** — **115.7% of G1**, **103.9% of ZGC**, **90.1% of Parallel**, and **7.68×–13.1× Shenandoah / Gen Shenandoah**.
- On `reference-array` (4,097-element sparse LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **732.5k ops/s** — **54.4% of G1**, **100.4% of ZGC**, and **4.91×–7.91× Shenandoah** (see caveat above regarding sparse 2-slot writes).

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![Native Scheduled Arrival p99.9 Latency](results/graphs/latency_p999_scheduled.svg)

![Native Scheduled Arrival p99.99 Latency](results/graphs/latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks. When a collector cannot sustain the offered rate on a 64 MiB heap, unfinished operations are shown in parentheses rather than dropped.

| Workload @ Rate | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 10,000,000/s | **88.0 / 605.0** | 82.0 / 714.0 | 109.0 / 1,344.0 | 73.0 / 728.0 | 81.0 / 822.0 | 589.0 / 1,712.0 | 212.0 / 1,424.0 |
| `allocation` @ 10,000,000/s | **52.0 / 553.0** | 1,168.0 / 1,648.0 | 1,136.0 / 2,560.0 | 884.0 / 1,856.0 | 4,352.0 / 6,016.0 | 1,441,792 / 1,441,792 (14,372,834 unfin) | 2,588,672 / 2,588,672 (25,812,876 unfin) |
| `roots` @ 5,000,000/s | **584.0 / 761.0** | 658.0 / 2,272.0 | 1,264.0 / 3,104.0 | 1,696.0 / 2,080.0 | 155.0 / 546.0 | 90,112 / 92,160 (148,461 unfin) | 491,520 / 491,520 (2,449,227 unfin) |
| `mixed` @ 5,000,000/s | **47.0 / 527.0** | 4,032.0 / 5,824.0 (476 unfin) | 3,232.0 / 5,120.0 | 1,456.0 / 3,648.0 | 2,592.0 / 3,136.0 | 3,309,568 / 3,309,568 (16,440,932 unfin) | 3,964,928 / 3,964,928 (19,750,711 unfin) |
| `reference-array` @ 350,000/s | **414.0 / 906.0** | 1,184.0 / 2,912.0 | 1,392.0 / 3,264.0 | 2,240.0 / 4,544.0 | 3,264.0 / 4,352.0 | 2,949,120 / 2,949,120 (1,032,112 unfin) | 3,670,016 / 3,670,016 (1,278,960 unfin) |

**Key tail-latency takeaways:**
- **`control` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **88.0 µs p99.9 / 605.0 µs p99.99** — G1 73.0 µs, ZGC 81.0 µs.
- **`allocation` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **52.0 µs p99.9 / 553.0 µs p99.99** — **17.0× lower p99.9 than G1** (884.0 µs), **83.7× lower than ZGC** (4,352.0 µs), **22.5× lower than Serial** and **21.8× lower than Parallel**.
- **`roots` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **584.0 µs p99.9 / 761.0 µs p99.99** — **2.90× lower p99.9 than G1** (1,696.0 µs), ZGC 155.0 µs, **1.13× lower than Serial** and **2.16× lower than Parallel**.
- **`mixed` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **47.0 µs p99.9 / 527.0 µs p99.99** — **31.0× lower p99.9 than G1** (1,456.0 µs), **55.1× lower than ZGC** (2,592.0 µs), **85.8× lower than Serial** and **68.8× lower than Parallel**.
- **`reference-array` @ 350,000/s**: Ristretto completes 100% of offered arrivals at **414.0 µs p99.9 / 906.0 µs p99.99** — **5.41× lower p99.9 than G1** (2,240.0 µs), **7.88× lower than ZGC** (3,264.0 µs), **2.86× lower than Serial** and **3.36× lower than Parallel**.

### Throughput vs. Tail-Latency Frontier

![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)

### Whole-Process Peak RSS, GC Activity & Max Observed Stalls (Saturation, 64 MiB Heap)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Workload | Ristretto RSS / GCs / Max Mutator Stall* | Serial RSS / Max GC Pause† | Parallel RSS / Max GC Pause† | G1 RSS / Max GC Pause† | ZGC RSS / Max GC Pause† | Shenandoah RSS / Max GC Pause† | Gen Shenandoah RSS / Max GC Pause† |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` | **74.8 MiB** / 0 / **0.17 ms** | 40.8 MiB / 0.000 ms | 41.2 MiB / 0.000 ms | 41.9 MiB / 0.000 ms | 43.3 MiB / 0.000 ms | 43.5 MiB / 0.000 ms | 44.0 MiB / 0.000 ms |
| `allocation` | **108.1 MiB** / 1,807 / **0.21 ms** | 59.8 MiB / 0.414 ms | 62.9 MiB / 1.274 ms | 83.4 MiB / 2.246 ms | 108.6 MiB / 0.029 ms | 104.9 MiB / 1.695 ms | 109.0 MiB / 0.722 ms |
| `roots` | **130.9 MiB** / 1,099 / **0.54 ms** | 60.5 MiB / 0.801 ms | 63.6 MiB / 2.004 ms | 83.7 MiB / 2.083 ms | 109.0 MiB / 0.029 ms | 105.5 MiB / 3.144 ms | 110.4 MiB / 1.564 ms |
| `mixed` | **132.5 MiB** / 5,415 / **1.35 ms** | 102.4 MiB / 5.287 ms | 63.3 MiB / 2.438 ms | 94.6 MiB / 2.288 ms | 108.9 MiB / 0.018 ms | 105.7 MiB / 1.489 ms | 109.2 MiB / 0.831 ms |
| `reference-array` | **132.1 MiB** / 17,521 / **1.39 ms** | 59.7 MiB / 0.450 ms | 62.7 MiB / 2.008 ms | 81.1 MiB / 4.787 ms | 108.5 MiB / 0.029 ms | 105.9 MiB / 2.234 ms | 107.6 MiB / 0.622 ms |

*\* Ristretto has **no global STW rendezvous by design**; this column reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us` median across forks)**: **0.54 ms** on `roots`, **1.35 ms** on `mixed`, and **1.39 ms** on `reference-array` saturation (and **1.09 ms** max scheduled-arrival response on `reference-array` @ 350k/s). This includes per-mutator handshake self-scans, proportional allocation assists, `100%` occupancy `make_room` recovery, and OS scheduling jitter.*

*† HotSpot columns report `-Xlog:gc*` **GC-phase STW pause maxima** (global stop-the-world pauses halting all mutator threads, excluding time-to-safepoint rendezvous).*

---

## 2. Mutator Stall Telemetry Audit (`--features pause-recorder`)

Captured with the cross-platform `ristretto-mutator-stall-v3` recorder (`Intel(R) Core(TM) i9-14900`, `Linux-7.0.0-44-generic-x86_64-with-glibc2.43`, pinned CPUs `[0, 2]`, `64 MiB` heap, `2` GC workers, runtime `ristretto-candidate-jit`, `2s` warmup + `5s` measured window, saturation).

Ristretto has **no global STW rendezvous by design** (`global_stw_rendezvous_by_design = false`), so mutators never wait on each other at global safepoints. Instead, `--features pause-recorder` instruments the **three concrete per-mutator GC stall sources**:
- **`handshake_self_scan`**: mutator time spent acknowledging a thread-local handshake and scanning its own stack/handle/SATB roots (`handshake.rs` / `tlab.rs`).
- **`allocation_assist`**: mutator time spent in cooperative `step()` during TLAB refill once heap occupancy exceeds 90% (`collector/allocation.rs`).
- **`make_room_recovery`**: mutator time spent synchronously driving collection to completion at 100% occupancy or block exhaustion (`collector/allocation.rs`).

| Workload | Measured Window (s) | Measured GCs | Lifetime GCs | Handshake Self-Scans (`count (p99 / max)`) | Allocation Assists (`count (p99 / max)`) | `make_room` Recoveries (`count (p99 / max)`) | Max Op `service_max` | Dropped | Complete |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `allocation` | 5 | 1,255 | 1,780 | 3,560 (650 ns / 25.1 µs) | 0 | 0 | 0.17 ms | 0 | `True` |
| `roots` | 5 | 720 | 1,033 | 2,064 (791 ns / 3.1 µs) | 0 | 0 | 3.00 ms | 0 | `True` |
| `mixed` | 5 | 3,406 | 4,830 | 9,660 (596 ns / 13.6 µs) | 38 (3.79 ms / 3.79 ms) | 0 | 3.79 ms | 0 | `True` |
| `reference-array` | 5 | 13,175 | 18,539 | 33,096 (408 ns / 4.5 µs) | 0 | 0 | 0.19 ms | 0 | `True` |
| `multi-thread` | 5 | 357 | 497 | 3,753 (766 ns / 4.7 µs) | 2,840 (18.86 ms / 48.11 ms) | 7 (36.49 ms / 36.49 ms) | 33.47 ms | 0 | `True` |
| `fragmentation` | 5 | 4,224 | 6,003 | 10,840 (509 ns / 11.0 µs) | 0 | 0 | 1.03 ms | 0 | `True` |
| **Total** | **30** | **23,137** | **32,682** | **62,973** | **2,878** | **7** | — | **0** | **`True`** |

*Per-kind stall columns cover the full instrumented collector lifetime (including warmup and teardown, e.g., any warmup `make_room_recovery`), while `Max Op service_max` covers the measured Java window.*

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

WebAssembly targets (`wasm32-wasip3` under `wasmtime 51.0.0 (32656dc48 2026-11-20)`) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, `2` GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`) on the same host (`Intel(R) Core(TM) i9-14900`).

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)

| Workload | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **212,082** | 310,376 | 5,675,344 | 5,733,863 | 6,001,346 | 5,776,539 | 5,477,122 | 5,795,573 |
| `allocation` | **178,259** | 274,660 | 4,422,940 | 4,405,470 | 4,568,879 | 4,335,044 | 4,186,024 | 4,432,975 |
| `roots` | **38,710** | 48,211 | 1,592,294 | 1,582,312 | 1,654,788 | 1,599,899 | 1,580,466 | 1,580,081 |
| `mixed` | **167,271** | 262,139 | 3,552,484 | 3,624,835 | 3,457,294 | 3,402,972 | 1,297,318 | 981,551 |
| `reference-array` | **80,386** | 132,104 | 1,573,358 | 1,426,219 | 1,125,673 | 668,886 | 137,852 | 112,557 |

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)

![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks (`0` unfinished across all 8 runtimes and all 5 workloads) (unfinished operations shown in parentheses if non-zero):

| Workload @ Rate | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 100,000/s | **8.0 / 108.0** | 6.0 / 81.0 | 2.0 / 44.0 | 2.0 / 60.0 | 2.0 / 70.0 | 2.0 / 78.0 | 2.0 / 67.0 | 2.0 / 19.0 |
| `allocation` @ 100,000/s | **94.0 / 174.0** | 9.0 / 112.0 | 3.0 / 180.0 | 3.0 / 310.0 | 3.0 / 221.0 | 9.0 / 129.0 | 3.0 / 111.0 | 3.0 / 58.0 |
| `roots` @ 20,000/s | **62.0 / 141.0** | 35.0 / 148.0 | 3.0 / 337.0 | 4.0 / 390.0 | 3.0 / 23.0 | 47.0 / 1,296.0 | 4.0 / 37.0 | 3.0 / 42.0 |
| `mixed` @ 80,000/s | **63.0 / 137.0** | 33.0 / 101.0 | 252.0 / 426.0 | 311.0 / 562.0 | 126.0 / 709.0 | 62.0 / 187.0 | 31.0 / 117.0 | 41.0 / 782.0 |
| `reference-array` @ 40,000/s | **290.0 / 418.0** | 16.0 / 88.0 | 252.0 / 323.0 | 400.0 / 575.0 | 336.0 / 771.0 | 98.0 / 194.0 | 186.0 / 973.0 | 122.0 / 899.0 |

**Key WASM/WASI (`wasm32-wasip3`) takeaways:**
- **Complete `wasm32-wasip3` execution (30/30 WASI runs passed)** with `0` unfinished scheduled operations and cooperative GC active across allocating workloads (`24`–`1,546` collections/run in saturation).
- **Cooperative single-threaded tail latency (`workers = 0`)**:
  - `allocation` @ 100,000/s: **94.0 µs p99.9 / 174.0 µs p99.99**.
  - `mixed` @ 80,000/s: **63.0 µs p99.9 / 137.0 µs p99.99**.
  - `reference-array` @ 40,000/s: **290.0 µs p99.9 / 418.0 µs p99.99**.
- **Max observed WASI cooperative mutator stalls (`service_max_us`, saturation)**: **0.11–0.19 ms** across all 5 workloads.
- Across all 5 workloads, `wasm-candidate` delivers **61–80%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **86.4–89.8 MiB** (including the Wasmtime runtime).

### WASM/WASI Throughput vs. Tail-Latency & Peak RSS

![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Workload | Ristretto WASI RSS / GCs / Max Stall | Ristretto Native Interp RSS / GCs / Max Stall | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **86.6 MiB** / 2 / 0.11 ms | 53.2 MiB / 0 / 0.34 ms | 35.3 MiB | 35.6 MiB | 36.3 MiB | 37.0 MiB | 37.7 MiB | 38.0 MiB |
| `allocation` | **88.3 MiB** / 80 / 0.16 ms | 81.5 MiB / 47 / 0.17 ms | 53.8 MiB | 56.8 MiB | 77.3 MiB | 99.6 MiB | 98.3 MiB | 102.0 MiB |
| `roots` | **87.7 MiB** / 24 / 0.19 ms | 71.3 MiB / 9 / 0.19 ms | 54.3 MiB | 57.4 MiB | 75.8 MiB | 100.1 MiB | 98.0 MiB | 99.9 MiB |
| `mixed` | **89.8 MiB** / 434 / 0.18 ms | 88.0 MiB / 195 / 0.26 ms | 97.0 MiB | 57.3 MiB | 88.4 MiB | 101.5 MiB | 98.9 MiB | 102.3 MiB |
| `reference-array` | **86.4 MiB** / 1,546 / 0.19 ms | 62.7 MiB / 1,856 / 0.38 ms | 53.8 MiB | 56.4 MiB | 74.9 MiB | 101.6 MiB | 97.4 MiB | 101.6 MiB |

---

## Reproducing Results & Regenerating Graphs

All benchmark datasets and graph-generation scripts are checked into this directory. No external Python packages (such as `matplotlib`) are required — the SVG generator uses the Python 3.11+ standard library only.

### 1. Build Native, Pause-Audit & WASI Benchmark Drivers

```sh
cargo build --release --locked -p ristretto_vm --example gc_compare
cargo build --release --locked -p ristretto_vm --features pause-recorder --target-dir target/pause-audit --example gc_compare
rustup target add wasm32-wasip3
cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example gc_compare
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

# WASM/WASI (wasm32-wasip3 / Wasmtime) & Interpreter comparison
python3 benchmarks/gc/run_openjdk_comparison.py \
  --mode wasi \
  --jdk "$JAVA_HOME" \
  --wasm target/wasm32-wasip3/release/examples/gc_compare.wasm \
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
