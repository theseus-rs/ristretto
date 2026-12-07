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
| **OpenJDK** | `openjdk version "25.0.3" 2026-04-21 LTS` (OpenJDK Runtime Environment Corretto-25.0.3.9.1 (build 25.0.3+9-LTS)) | `openjdk version "25.0.3" 2026-04-21 LTS` |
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
- **`2×` heap commit / higher peak RSS tradeoff**: Ristretto's non-compacting Immix `Arena` reserves `2× max_heap_bytes` of virtual address space and retains up to `2× max_heap_bytes` of initialized blocks before `madvise` decommit to avoid repeated OS page faults during rapid block recycling. On a 64 MiB heap, this yields `101.7–149.4 MiB` whole-process peak RSS (`1.23–1.83×` OpenJDK G1's `81.8–95.1 MiB`, and `0.94–1.38×` ZGC's `108.5–108.8 MiB`).
- **Pause metric comparability**: HotSpot's `-Xlog:gc*` logs **GC-phase global STW pauses** (which halt all mutators globally, omitting safepoint rendezvous time). Ristretto has **no global STW rendezvous by design**, so comparing HotSpot STW logs against a hardcoded `0 ms` for Ristretto would be misleading; instead, Section 1 reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us`)** and Section 2 reports per-kind mutator stalls from `--features pause-recorder`.

---

## 1. Native JIT Comparison: Ristretto Immix JIT vs. All OpenJDK 25 GCs

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![Native Saturation Throughput](results/graphs/throughput_saturation.svg)

| Workload | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) | Ristretto vs G1 | Ristretto vs ZGC |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **27,663,342** | 38,486,765 | 38,677,194 | 38,309,383 | 38,397,383 | 38,390,374 | 38,570,232 | **72.2%** | **72.0%** |
| `allocation` | **19,403,109** | 37,357,246 | 36,185,933 | 29,034,895 | 35,725,496 | 5,856,457 | 5,643,247 | **66.8%** | **54.3%** |
| `roots` | **3,214,189** | 18,110,893 | 17,926,028 | 18,650,779 | 19,005,330 | 3,996,642 | 4,065,646 | **17.2%** | **16.9%** |
| `mixed` | **12,099,682** | 16,851,983 | 15,130,736 | 12,463,607 | 15,320,462 | 1,585,367 | 1,598,257 | **97.1%** | **79.0%** |
| `reference-array` | **955,439** | 2,376,963 | 1,850,649 | 1,533,152 | 817,682 | 114,087 | 122,578 | **62.3%** | **116.8%** |

**Key saturation takeaways:**
- On `allocation`, Ristretto reaches **19.40M ops/s** (**66.8% of G1**, **3.31× Shenandoah**, **3.44× Gen Shenandoah**).
- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **12.10M ops/s** — **97.1% of G1**, **79.0% of ZGC**, **80.0% of Parallel**, and **7.63×–7.57× Shenandoah / Gen Shenandoah**.
- On `reference-array` (4,097-element sparse LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **955.4k ops/s** — **62.3% of G1**, **116.8% of ZGC**, and **8.37×–7.79× Shenandoah** (see caveat above regarding sparse 2-slot writes).

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![Native Scheduled Arrival p99.9 Latency](results/graphs/latency_p999_scheduled.svg)

![Native Scheduled Arrival p99.99 Latency](results/graphs/latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks. When a collector cannot sustain the offered rate on a 64 MiB heap, unfinished operations are shown in parentheses rather than dropped.

| Workload @ Rate | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 10,000,000/s | **5.0 / 166.0** | 28.0 / 436.0 | 66.0 / 634.0 | 54.0 / 643.0 | 26.0 / 380.0 | 63.0 / 664.0 | 16.0 / 514.0 |
| `allocation` @ 10,000,000/s | **161.0 / 776.0** | 297.0 / 1,472.0 | 1,168.0 / 2,624.0 | 1,824.0 / 3,648.0 | 173.0 / 483.0 | 2,260,992 / 2,260,992 (22,357,822 unfin) | 2,326,528 / 2,326,528 (23,183,981 unfin) |
| `roots` @ 5,000,000/s | **1,851,392 / 1,851,392 (9,230,504 unfin)** | 511.0 / 1,072.0 | 1,360.0 / 3,040.0 | 2,240.0 / 3,520.0 | 105.0 / 189.0 | 1,040,384 / 1,040,384 (5,189,215 unfin) | 925,696 / 925,696 (4,570,927 unfin) |
| `mixed` @ 5,000,000/s | **54.0 / 302.0** | 3,392.0 / 3,648.0 | 2,240.0 / 2,976.0 | 955.0 / 2,208.0 | 235.0 / 1,216.0 | 3,440,640 / 3,440,640 (17,134,532 unfin) | 3,440,640 / 3,440,640 (17,199,828 unfin) |
| `reference-array` @ 350,000/s | **26.0 / 157.0** | 423.0 / 2,144.0 | 956.0 / 3,040.0 | 2,304.0 / 4,800.0 | 814.0 / 1,936.0 | 3,375,104 / 3,375,104 (1,172,917 unfin) | 3,211,264 / 3,211,264 (1,119,862 unfin) |

**Key tail-latency takeaways:**
- **`control` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **5.0 µs p99.9 / 166.0 µs p99.99** — **10.8× lower p99.9 than G1** (54.0 µs), **5.20× lower than ZGC** (26.0 µs), **5.60× lower than Serial** and **13.2× lower than Parallel**.
- **`allocation` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **161.0 µs p99.9 / 776.0 µs p99.99** — **11.3× lower p99.9 than G1** (1,824.0 µs), **1.07× lower than ZGC** (173.0 µs), **1.84× lower than Serial** and **7.25× lower than Parallel**.
- **`roots` @ 5,000,000/s**: Ristretto saturates at **3.21M ops/s** (`9,230,504` unfinished), reflecting barrier overhead on this pointer-write-dense loop (targeted for write-barrier elision in the follow-up JIT pass).
- **`mixed` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **54.0 µs p99.9 / 302.0 µs p99.99** — **17.7× lower p99.9 than G1** (955.0 µs), **4.35× lower than ZGC** (235.0 µs), **62.8× lower than Serial** and **41.5× lower than Parallel**.
- **`reference-array` @ 350,000/s**: Ristretto completes 100% of offered arrivals at **26.0 µs p99.9 / 157.0 µs p99.99** — **88.6× lower p99.9 than G1** (2,304.0 µs), **31.3× lower than ZGC** (814.0 µs), **16.3× lower than Serial** and **36.8× lower than Parallel**.

### Throughput vs. Tail-Latency Frontier

![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)

### Whole-Process Peak RSS, GC Activity & Max Observed Stalls (Saturation, 64 MiB Heap)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Workload | Ristretto RSS / GCs / Max Mutator Stall* | Serial RSS / Max GC Pause† | Parallel RSS / Max GC Pause† | G1 RSS / Max GC Pause† | ZGC RSS / Max GC Pause† | Shenandoah RSS / Max GC Pause† | Gen Shenandoah RSS / Max GC Pause† |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` | **82.5 MiB** / 0 / **0.17 ms** | 40.6 MiB / 0.000 ms | 41.0 MiB / 0.000 ms | 42.0 MiB / 0.000 ms | 43.7 MiB / 0.000 ms | 43.4 MiB / 0.000 ms | 43.5 MiB / 0.000 ms |
| `allocation` | **111.5 MiB** / 1,618 / **0.18 ms** | 59.4 MiB / 0.407 ms | 62.6 MiB / 0.671 ms | 83.0 MiB / 0.725 ms | 108.3 MiB / 0.028 ms | 103.9 MiB / 0.143 ms | 108.9 MiB / 0.695 ms |
| `roots` | **112.1 MiB** / 472 / **0.18 ms** | 60.2 MiB / 0.742 ms | 63.3 MiB / 1.505 ms | 83.5 MiB / 1.374 ms | 97.0 MiB / 0.030 ms | 103.7 MiB / 1.306 ms | 108.4 MiB / 0.683 ms |
| `mixed` | **123.7 MiB** / 5,136 / **0.18 ms** | 102.7 MiB / 3.649 ms | 63.1 MiB / 1.476 ms | 95.1 MiB / 2.347 ms | 108.2 MiB / 0.027 ms | 105.5 MiB / 5.903 ms | 109.1 MiB / 1.818 ms |
| `reference-array` | **109.9 MiB** / 19,437 / **0.18 ms** | 59.7 MiB / 0.414 ms | 63.0 MiB / 2.002 ms | 81.8 MiB / 0.918 ms | 108.3 MiB / 0.020 ms | 104.1 MiB / 6.161 ms | 107.3 MiB / 1.657 ms |

*\* Ristretto has **no global STW rendezvous by design**; this column reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us` median across forks)**: **0.18 ms** on `roots`, **0.18 ms** on `mixed`, and **0.18 ms** on `reference-array` saturation (and **0.44 ms** max scheduled-arrival response on `reference-array` @ 350k/s). This includes per-mutator handshake self-scans, proportional allocation assists, `100%` occupancy `make_room` recovery, and OS scheduling jitter.*

*† HotSpot columns report `-Xlog:gc*` **GC-phase STW pause maxima** (global stop-the-world pauses halting all mutator threads, excluding time-to-safepoint rendezvous).*

---

## 2. Mutator Stall Telemetry Audit (`--features pause-recorder`)

Captured with the cross-platform `ristretto-mutator-stall-v3` recorder (`Apple M3 Max`, `macOS-27.2.1-arm64-arm-64bit-Mach-O`, `64 MiB` heap, `2` GC workers, runtime `ristretto-candidate-jit`, `2s` warmup + `5s` measured window, saturation).

Ristretto has **no global STW rendezvous by design** (`global_stw_rendezvous_by_design = false`), so mutators never wait on each other at global safepoints. Instead, `--features pause-recorder` instruments the **three concrete per-mutator GC stall sources**:
- **`handshake_self_scan`**: mutator time spent acknowledging a thread-local handshake and scanning its own stack/handle/SATB roots (`handshake.rs` / `tlab.rs`).
- **`allocation_assist`**: mutator time spent in cooperative `step()` during TLAB refill once heap occupancy exceeds 90% (`collector/allocation.rs`).
- **`make_room_recovery`**: mutator time spent synchronously driving collection to completion at 100% occupancy or block exhaustion (`collector/allocation.rs`).

| Workload | Measured Window (s) | Measured GCs | Lifetime GCs | Handshake Self-Scans (`count (p99 / max)`) | Allocation Assists (`count (p99 / max)`) | `make_room` Recoveries (`count (p99 / max)`) | Max Op `service_max` | Dropped | Complete |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `allocation` | 5 | 720 | 1,207 | 2,414 (1.3 µs / 5.4 µs) | 0 | 0 | 0.13 ms | 0 | `True` |
| `roots` | 5 | 690 | 1,025 | 2,050 (1.3 µs / 7.2 µs) | 0 | 0 | 0.13 ms | 0 | `True` |
| `mixed` | 5 | 3,636 | 5,294 | 10,588 (958 ns / 5.6 µs) | 0 | 0 | 0.17 ms | 0 | `True` |
| `reference-array` | 5 | 17,102 | 23,714 | 41,311 (458 ns / 6.6 µs) | 0 | 1 (647.7 µs / 647.7 µs) | 0.20 ms | 0 | `True` |
| `multi-thread` | 5 | 1,092 | 1,670 | 6,201 (3.8 µs / 34.3 µs) | 0 | 0 | 0.16 ms | 0 | `True` |
| `fragmentation` | 5 | 8,485 | 11,955 | 21,493 (541 ns / 5.7 µs) | 0 | 0 | 0.18 ms | 0 | `True` |
| **Total** | **30** | **31,725** | **44,865** | **84,057** | **0** | **1** | — | **0** | **`True`** |

*Per-kind stall columns cover the full instrumented collector lifetime (including warmup and teardown, e.g., any warmup `make_room_recovery`), while `Max Op service_max` covers the measured Java window.*

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

WebAssembly targets (`wasm32-wasip3` under `wasmtime 51.0.0 (32656dc48 2026-11-20)`) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, `2` GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`) on the same host (`Intel(R) Core(TM) i9-14900`).

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)

| Workload | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **239,055** | 413,022 | 5,633,881 | 5,708,698 | 5,976,469 | 5,853,456 | 5,380,923 | 5,444,628 |
| `allocation` | **201,665** | 346,667 | 4,494,947 | 4,466,346 | 4,605,215 | 4,472,717 | 4,120,594 | 4,332,468 |
| `roots` | **42,121** | 57,089 | 1,606,292 | 1,612,745 | 1,655,678 | 1,602,701 | 1,572,332 | 1,552,969 |
| `mixed` | **187,244** | 329,486 | 3,532,111 | 3,602,354 | 3,480,925 | 3,522,056 | 1,133,454 | 1,036,936 |
| `reference-array` | **95,935** | 159,492 | 1,554,575 | 1,381,975 | 1,134,081 | 664,183 | 107,246 | 109,620 |

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)

![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks (`0` unfinished across all 8 runtimes and all 5 workloads) (unfinished operations shown in parentheses if non-zero):

| Workload @ Rate | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 100,000/s | **12.0 / 112.0** | 5.0 / 69.0 | 3.0 / 74.0 | 3.0 / 79.0 | 3.0 / 35.0 | 3.0 / 72.0 | 3.0 / 30.0 | 2.0 / 9.0 |
| `allocation` @ 100,000/s | **131.0 / 186.0** | 8.0 / 110.0 | 9.0 / 631.0 | 6.0 / 346.0 | 3.0 / 243.0 | 8.0 / 113.0 | 3.0 / 89.0 | 3.0 / 66.0 |
| `roots` @ 20,000/s | **80.0 / 166.0** | 52.0 / 656.0 | 3.0 / 211.0 | 10.0 / 923.0 | 3.0 / 727.0 | 85.0 / 1,136.0 | 5.0 / 51.0 | 5.0 / 266.0 |
| `mixed` @ 80,000/s | **259.0 / 531.0** | 31.0 / 77.0 | 275.0 / 457.0 | 304.0 / 611.0 | 160.0 / 819.0 | 75.0 / 192.0 | 30.0 / 110.0 | 47.0 / 139.0 |
| `reference-array` @ 40,000/s | **308.0 / 377.0** | 14.0 / 73.0 | 234.0 / 309.0 | 419.0 / 722.0 | 312.0 / 1,040.0 | 89.0 / 190.0 | 354.0 / 997.0 | 46.0 / 147.0 |

**Key WASM/WASI (`wasm32-wasip3`) takeaways:**
- **Complete `wasm32-wasip3` execution (30/30 WASI runs passed)** with `0` unfinished scheduled operations and cooperative GC active across allocating workloads (`14`–`1,045` collections/run in saturation).
- **Cooperative single-threaded tail latency (`workers = 0`)**:
  - `allocation` @ 100,000/s: **131.0 µs p99.9 / 186.0 µs p99.99**.
  - `mixed` @ 80,000/s: **259.0 µs p99.9 / 531.0 µs p99.99**.
  - `reference-array` @ 40,000/s: **308.0 µs p99.9 / 377.0 µs p99.99**.
- **Max observed WASI cooperative mutator stalls (`service_max_us`, saturation)**: **0.03–0.42 ms** across all 5 workloads.
- Across all 5 workloads, `wasm-candidate` delivers **57–74%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **84.6–91.3 MiB** (including the Wasmtime runtime).

### WASM/WASI Throughput vs. Tail-Latency & Peak RSS

![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Workload | Ristretto WASI RSS / GCs / Max Stall | Ristretto Native Interp RSS / GCs / Max Stall | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **84.6 MiB** / 2 / 0.03 ms | 51.4 MiB / 0 / 0.17 ms | 35.5 MiB | 35.6 MiB | 36.3 MiB | 37.1 MiB | 37.7 MiB | 38.1 MiB |
| `allocation` | **88.2 MiB** / 55 / 0.19 ms | 79.4 MiB / 51 / 0.17 ms | 54.0 MiB | 56.9 MiB | 77.1 MiB | 99.6 MiB | 97.8 MiB | 100.2 MiB |
| `roots` | **87.3 MiB** / 14 / 0.25 ms | 68.9 MiB / 11 / 0.18 ms | 54.2 MiB | 57.2 MiB | 75.8 MiB | 100.1 MiB | 97.9 MiB | 99.7 MiB |
| `mixed` | **91.3 MiB** / 477 / 0.42 ms | 86.1 MiB / 296 / 0.17 ms | 96.7 MiB | 58.6 MiB | 88.4 MiB | 100.8 MiB | 98.4 MiB | 101.7 MiB |
| `reference-array` | **85.5 MiB** / 1,045 / 0.30 ms | 85.6 MiB / 2,519 / 0.52 ms | 53.6 MiB | 56.6 MiB | 75.3 MiB | 101.6 MiB | 97.2 MiB | 101.7 MiB |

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
