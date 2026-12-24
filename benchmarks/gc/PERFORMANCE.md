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
- **`2×` heap commit / higher peak RSS tradeoff**: Ristretto's non-compacting Immix `Arena` reserves `2× max_heap_bytes` of virtual address space and retains up to `2× max_heap_bytes` of initialized blocks before `madvise` decommit to avoid repeated OS page faults during rapid block recycling. On a 64 MiB heap, this yields `139.9–202.8 MiB` whole-process peak RSS on allocating workloads (`1.53–2.48×` OpenJDK G1's `81.9–94.8 MiB`, and `1.29–1.87×` ZGC's `99.7–109.3 MiB`).
- **Pause metric comparability**: HotSpot's `-Xlog:gc*` logs **GC-phase global STW pauses** (which halt all mutators globally, omitting safepoint rendezvous time). Ristretto has **no global STW rendezvous by design**, so comparing HotSpot STW logs against a hardcoded `0 ms` for Ristretto would be misleading; instead, Section 1 reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us`)** and Section 2 reports per-kind mutator stalls from `--features pause-recorder`.

---

## 1. Native JIT Comparison: Ristretto Immix JIT vs. All OpenJDK 25 GCs

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![Native Saturation Throughput](results/graphs/throughput_saturation.svg)

| Workload | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) | Ristretto vs G1 | Ristretto vs ZGC |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **24,473,899** | 37,499,104 | 37,666,909 | 37,667,917 | 37,476,100 | 37,602,778 | 37,423,202 | **65.0%** | **65.3%** |
| `allocation` | **21,166,794** | 36,434,659 | 35,415,276 | 28,885,129 | 35,319,085 | 6,636,687 | 5,675,689 | **73.3%** | **59.9%** |
| `roots` | **11,418,671** | 17,866,425 | 17,880,171 | 18,349,862 | 18,924,834 | 4,679,808 | 4,490,077 | **62.2%** | **60.3%** |
| `mixed` | **12,523,867** | 16,477,442 | 13,331,507 | 12,284,630 | 14,974,191 | 2,337,560 | 1,722,779 | **101.9%** | **83.6%** |
| `reference-array` | **2,350,882** | 2,312,046 | 1,738,193 | 1,506,910 | 826,571 | 161,561 | 141,362 | **156.0%** | **284.4%** |

**Key saturation takeaways:**
- On `allocation`, Ristretto reaches **21.17M ops/s** (**73.3% of G1**, **59.9% of ZGC**, **3.19× Shenandoah**, **3.73× Gen Shenandoah**).
- On `roots` (16-node linked-list allocation + traversal with JIT write-barrier elision), Ristretto reaches **11.42M ops/s** (**62.2% of G1**, **60.3% of ZGC**, **2.44× Shenandoah**, **2.54× Gen Shenandoah**).
- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **12.52M ops/s** — **101.9% of G1**, **83.6% of ZGC**, **93.9% of Parallel**, and **5.36×–7.27× Shenandoah / Gen Shenandoah**.
- On `reference-array` (4,097-element sparse LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **2.35M ops/s** — **156.0% of G1**, **284.4% of ZGC**, and **14.6×–16.6× Shenandoah** (see caveat above regarding sparse 2-slot writes).

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![Native Scheduled Arrival p99.9 Latency](results/graphs/latency_p999_scheduled.svg)

![Native Scheduled Arrival p99.99 Latency](results/graphs/latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks. When a collector cannot sustain the offered rate on a 64 MiB heap, unfinished operations are shown in parentheses rather than dropped.

| Workload @ Rate | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 10,000,000/s | **20.0 / 678.0** | 59.0 / 579.0 | 58.0 / 611.0 | 71.0 / 590.0 | 55.0 / 581.0 | 714.0 / 2,688.0 | 95.0 / 844.0 |
| `allocation` @ 10,000,000/s | **24.0 / 651.0** | 3,520.0 / 5,504.0 | 1,424.0 / 2,240.0 | 2,528.0 / 4,096.0 | 220.0 / 699.0 | 1,900,544 / 1,900,544 (18,959,601 unfin) | 2,359,296 / 2,359,296 (23,338,959 unfin) |
| `roots` @ 5,000,000/s | **3,200.0 / 4,288.0** | 918.0 / 2,784.0 | 1,712.0 / 3,264.0 | 1,072.0 / 3,008.0 | 133.0 / 293.0 | 227,328 / 231,424 (1,151,317 unfin) | 761,856 / 761,856 (3,804,974 unfin) |
| `mixed` @ 5,000,000/s | **916.0 / 2,080.0** | 3,392.0 / 3,648.0 (1,204 unfin) | 2,688.0 / 3,456.0 | 1,312.0 / 2,880.0 | 1,616.0 / 3,008.0 | 2,785,280 / 2,785,280 (13,815,060 unfin) | 3,375,104 / 3,407,872 (16,898,004 unfin) |
| `reference-array` @ 350,000/s | **8,960.0 / 9,984.0** | 1,632.0 / 2,816.0 | 2,144.0 / 4,224.0 | 3,808.0 / 5,248.0 | 7,424.0 / 8,064.0 | 2,719,744 / 2,752,512 (953,946 unfin) | 3,702,784 / 3,702,784 (1,290,615 unfin) |

**Key tail-latency takeaways:**
- **`control` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **20.0 µs p99.9 / 678.0 µs p99.99** — **3.55× lower p99.9 than G1** (71.0 µs), **2.75× lower than ZGC** (55.0 µs), **2.95× lower than Serial** and **2.90× lower than Parallel**.
- **`allocation` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **24.0 µs p99.9 / 651.0 µs p99.99** — **105.3× lower p99.9 than G1** (2,528.0 µs), **9.17× lower than ZGC** (220.0 µs), **146.7× lower than Serial** and **59.3× lower than Parallel**.
- **`roots` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **3,200.0 µs p99.9 / 4,288.0 µs p99.99** — G1 1,072.0 µs, ZGC 133.0 µs.
- **`mixed` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **916.0 µs p99.9 / 2,080.0 µs p99.99** — **1.43× lower p99.9 than G1** (1,312.0 µs), **1.76× lower than ZGC** (1,616.0 µs), **3.70× lower than Serial** and **2.93× lower than Parallel**.
- **`reference-array` @ 350,000/s**: Ristretto completes 100% of offered arrivals at **8,960.0 µs p99.9 / 9,984.0 µs p99.99** — G1 3,808.0 µs, ZGC 7,424.0 µs.

### Throughput vs. Tail-Latency Frontier

![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)

### Whole-Process Peak RSS, GC Activity & Max Observed Stalls (Saturation, 64 MiB Heap)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Workload | Ristretto RSS / GCs / Max Mutator Stall* | Serial RSS / Max GC Pause† | Parallel RSS / Max GC Pause† | G1 RSS / Max GC Pause† | ZGC RSS / Max GC Pause† | Shenandoah RSS / Max GC Pause† | Gen Shenandoah RSS / Max GC Pause† |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` | **81.0 MiB** / 0 / **0.29 ms** | 41.1 MiB / 0.000 ms | 41.3 MiB / 0.000 ms | 42.6 MiB / 0.000 ms | 43.7 MiB / 0.000 ms | 43.7 MiB / 0.000 ms | 43.9 MiB / 0.000 ms |
| `allocation` | **139.9 MiB** / 1,610 / **0.17 ms** | 59.7 MiB / 0.422 ms | 62.7 MiB / 0.737 ms | 83.5 MiB / 2.245 ms | 108.5 MiB / 0.026 ms | 104.4 MiB / 0.282 ms | 108.0 MiB / 0.857 ms |
| `roots` | **146.9 MiB** / 1,579 / **3.00 ms** | 60.4 MiB / 0.772 ms | 63.5 MiB / 1.198 ms | 83.8 MiB / 5.024 ms | 99.7 MiB / 0.023 ms | 105.2 MiB / 0.842 ms | 108.5 MiB / 0.263 ms |
| `mixed` | **145.0 MiB** / 4,385 / **0.17 ms** | 102.6 MiB / 3.823 ms | 63.1 MiB / 2.418 ms | 94.8 MiB / 4.440 ms | 109.3 MiB / 0.022 ms | 104.5 MiB / 3.829 ms | 109.0 MiB / 1.651 ms |
| `reference-array` | **202.8 MiB** / 18,637 / **4.10 ms** | 59.8 MiB / 0.453 ms | 62.8 MiB / 0.814 ms | 81.9 MiB / 3.441 ms | 108.5 MiB / 0.026 ms | 103.3 MiB / 3.938 ms | 107.7 MiB / 1.324 ms |

*\* Ristretto has **no global STW rendezvous by design**; this column reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us` median across forks)**: **3.00 ms** on `roots`, **0.17 ms** on `mixed`, and **4.10 ms** on `reference-array` saturation (and **10.40 ms** max scheduled-arrival response on `reference-array` @ 350k/s). This includes per-mutator handshake self-scans, proportional allocation assists, `100%` occupancy `make_room` recovery, and OS scheduling jitter.*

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
| `allocation` | 5 | 915 | 1,394 | 2,788 (1.3 µs / 3.5 µs) | 32 (3.35 ms / 3.35 ms) | 0 | 0.72 ms | 0 | `True` |
| `roots` | 5 | 898 | 1,331 | 2,662 (1.1 µs / 14.0 µs) | 177 (382.3 µs / 740.1 µs) | 1 (5.36 ms / 5.36 ms) | 0.18 ms | 0 | `True` |
| `mixed` | 5 | 2,623 | 3,817 | 7,634 (1.3 µs / 16.8 µs) | 8 (2.82 ms / 2.82 ms) | 0 | 0.17 ms | 0 | `True` |
| `reference-array` | 5 | 12,266 | 16,812 | 33,622 (679 ns / 19.5 µs) | 676 (73.4 µs / 1.04 ms) | 15,077 (620.3 µs / 3.94 ms) | 1.62 ms | 0 | `True` |
| `multi-thread` | 5 | 619 | 863 | 6,900 (1.8 µs / 9.7 µs) | 36,746 (3.39 ms / 26.19 ms) | 766 (70.60 ms / 80.75 ms) | 70.61 ms | 0 | `True` |
| `fragmentation` | 5 | 1,737 | 2,437 | 4,872 (1.3 µs / 4.8 µs) | 23,491 (123.8 µs / 3.83 ms) | 755 (6.82 ms / 9.74 ms) | 9.74 ms | 0 | `True` |
| **Total** | **30** | **19,058** | **26,654** | **58,478** | **61,130** | **16,599** | — | **0** | **`True`** |

*Per-kind stall columns cover the full instrumented collector lifetime (including warmup and teardown, e.g., any warmup `make_room_recovery`), while `Max Op service_max` covers the measured Java window.*

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

WebAssembly targets (`wasm32-wasip3` under `wasmtime 51.0.0 (32656dc48 2026-11-20)`) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, `2` GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`) on the same host (`Intel(R) Core(TM) i9-14900`).

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)

| Workload | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **450,289** | 840,525 | 5,567,735 | 4,973,420 | 5,074,856 | 5,217,099 | 5,654,306 | 5,677,845 |
| `allocation` | **298,233** | 724,491 | 4,260,443 | 4,261,385 | 4,332,075 | 2,998,018 | 4,208,351 | 4,263,585 |
| `roots` | **141,314** | 222,492 | 1,345,305 | 1,457,602 | 1,478,179 | 1,379,375 | 1,324,584 | 1,501,917 |
| `mixed` | **367,913** | 693,665 | 3,462,088 | 3,388,089 | 3,409,172 | 3,435,060 | 1,292,641 | 991,066 |
| `reference-array` | **124,861** | 188,969 | 1,423,726 | 965,072 | 883,109 | 369,326 | 173,994 | 89,294 |

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)

![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks (`0` unfinished across all 8 runtimes and all 5 workloads) (unfinished operations shown in parentheses if non-zero):

| Workload @ Rate | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 100,000/s | **12.0 / 105.0** | 4.0 / 12.0 | 2.0 / 76.0 | 2.0 / 61.0 | 2.0 / 83.0 | 2.0 / 52.0 | 2.0 / 79.0 | 98.0 / 1,952.0 |
| `allocation` @ 100,000/s | **10.0 / 89.0** | 8.0 / 145.0 | 19.0 / 333.0 | 6.0 / 517.0 | 4.0 / 481.0 | 749.0 / 1,312.0 | 3.0 / 970.0 | 4.0 / 312.0 |
| `roots` @ 20,000/s | **15.0 / 67.0** | 21.0 / 1,012.0 | 3.0 / 245.0 | 6.0 / 771.0 | 3.0 / 1,007.0 | 5.0 / 571.0 | 2.0 / 11.0 | 3.0 / 18.0 |
| `mixed` @ 80,000/s | **42.0 / 80.0** | 63.0 / 146.0 | 209.0 / 371.0 | 512.0 / 1,088.0 | 278.0 / 654.0 | 734.0 / 1,040.0 | 51.0 / 900.0 | 788.0 / 1,056.0 |
| `reference-array` @ 40,000/s | **75.0 / 115.0** | 161.0 / 479.0 | 106.0 / 140.0 | 601.0 / 2,304.0 | 2,656.0 / 2,848.0 | 1,072.0 / 2,752.0 | 1,019.0 / 1,152.0 | 2,176.0 / 2,944.0 |

**Key WASM/WASI (`wasm32-wasip3`) takeaways:**
- **Complete `wasm32-wasip3` execution (30/30 WASI runs passed)** with `0` unfinished scheduled operations and cooperative GC active across allocating workloads (`14`–`356` collections/run in saturation).
- **Cooperative single-threaded tail latency (`workers = 0`)**:
  - `allocation` @ 100,000/s: **10.0 µs p99.9 / 89.0 µs p99.99**.
  - `mixed` @ 80,000/s: **42.0 µs p99.9 / 80.0 µs p99.99**.
  - `reference-array` @ 40,000/s: **75.0 µs p99.9 / 115.0 µs p99.99**.
- **Max observed WASI cooperative mutator stalls (`service_max_us`, saturation)**: **0.02–0.20 ms** across all 5 workloads.
- Across all 5 workloads, `wasm-candidate` delivers **41–66%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **115.8–167.4 MiB** (including the Wasmtime runtime).

### WASM/WASI Throughput vs. Tail-Latency & Peak RSS

![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Workload | Ristretto WASI RSS / GCs / Max Stall | Ristretto Native Interp RSS / GCs / Max Stall | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **115.8 MiB** / 2 / 0.02 ms | 59.9 MiB / 0 / 0.03 ms | 35.4 MiB | 35.7 MiB | 36.5 MiB | 37.6 MiB | 37.7 MiB | 38.2 MiB |
| `allocation` | **126.7 MiB** / 25 / 0.15 ms | 88.2 MiB / 103 / 0.28 ms | 53.9 MiB | 57.2 MiB | 75.5 MiB | 101.5 MiB | 98.5 MiB | 99.7 MiB |
| `roots` | **127.8 MiB** / 14 / 0.14 ms | 94.2 MiB / 25 / 1.59 ms | 54.4 MiB | 57.1 MiB | 75.7 MiB | 94.3 MiB | 98.5 MiB | 100.3 MiB |
| `mixed` | **167.4 MiB** / 126 / 0.20 ms | 139.4 MiB / 224 / 0.22 ms | 96.9 MiB | 57.3 MiB | 88.5 MiB | 101.6 MiB | 99.1 MiB | 101.5 MiB |
| `reference-array` | **119.1 MiB** / 356 / 0.19 ms | 136.1 MiB / 1,242 / 5.79 ms | 54.2 MiB | 56.1 MiB | 75.2 MiB | 101.5 MiB | 99.9 MiB | 101.5 MiB |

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
