# Ristretto GC Performance Benchmarks

Measured end-to-end GC performance comparing **Ristretto's unified Generational Immix GC** (Native Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **all six reclaiming OpenJDK 25 HotSpot GC implementations** (`Serial`, `Parallel`, `G1`, `Generational ZGC`, `Shenandoah`, and `Generational Shenandoah`).

Ristretto's collector has **no global stop-the-world (STW) rendezvous by design** (mutator threads never wait for all other mutators to stop simultaneously), but individual mutators still experience bounded per-thread stalls from thread-local handshake self-scans, `>90%` occupancy allocation assists, and `100%` occupancy `make_room` recovery. All tables below report Ristretto's actual observed mutator stalls (`service_max_us` and `pause-recorder` telemetry) alongside HotSpot GC pauses.

All charts below are vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).

---

## Test Environment & Methodology

| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |
|---|---|---|
| **CPU** | Intel(R) Core(TM) i9-14900 (32 logical CPUs) | Apple M3 Max (16 logical CPUs) |
| **Memory** | 61.5 GiB RAM | 64.0 GiB RAM |
| **OS / Kernel** | `Linux-7.0.0-44-generic-x86_64-with-glibc2.43` | `macOS-27.2.1-arm64-arm-64bit-Mach-O` |
| **Rust Toolchain** | `rustc 1.100.0 (0ef1bc386 2026-11-09)` | `rustc 1.100.1 (20ddd0171 2026-11-25)` |
| **OpenJDK** | `openjdk version "25.0.3" 2026-04-21 LTS` (OpenJDK Runtime Environment Corretto-25.0.3.9.1 (build 25.0.3+9-LTS)) | `openjdk version "25.0.5" 2026-10-20 LTS` |
| **Wasmtime** | — | `wasmtime 48.0.11 (4a166e807 2026-12-04)` (`wasm32-wasip3`) |
| **CPU Affinity** | Pinned Linux CPUs `[0, 2]` (`-XX:ActiveProcessorCount=2`) | Unpinned (`-XX:ActiveProcessorCount=2`) |
| **Managed Heap Limit** | `64 MiB` (`-Xms64m -Xmx64m`) | `64 MiB` (`-Xms64m -Xmx64m`) |
| **GC Worker Threads** | `2` (Ristretto native) / HotSpot default on 2 CPUs | `0` (WASI cooperative) / `2` (Ristretto native interp) / HotSpot `-Xint` |
| **Measurement Window** | `3s` warmup + `5s` measured × `3` independent forks (median) | `1s` warmup + `2s` measured × `3` independent forks (median) |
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
| `control` | **27,933,466** | 38,764,950 | 38,375,040 | 36,374,561 | 38,665,713 | 38,334,589 | 37,105,637 | **76.8%** | **72.2%** |
| `allocation` | **29,331,769** | 37,437,856 | 36,740,419 | 29,748,455 | 36,332,621 | 6,036,524 | 5,529,966 | **98.6%** | **80.7%** |
| `roots` | **12,154,662** | 18,407,609 | 17,571,046 | 18,120,195 | 18,639,257 | 4,507,108 | 4,005,644 | **67.1%** | **65.2%** |
| `mixed` | **14,329,433** | 16,237,227 | 14,636,100 | 11,432,089 | 13,620,948 | 1,520,839 | 1,540,328 | **125.3%** | **105.2%** |
| `reference-array` | **1,842,346** | 2,291,137 | 1,776,975 | 1,431,590 | 807,123 | 107,228 | 123,601 | **128.7%** | **228.3%** |

**Key saturation takeaways:**
- On `allocation`, Ristretto reaches **29.33M ops/s** (**98.6% of G1**, **4.86× Shenandoah**, **5.30× Gen Shenandoah**).
- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **14.33M ops/s** — **125.3% of G1**, **105.2% of ZGC**, **97.9% of Parallel**, and **>9.3× Shenandoah / Gen Shenandoah**.
- On `reference-array` (4,097-element sparse LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **1.84M ops/s** — **128.7% of G1**, **228.3% of ZGC**, **103.7% of Parallel**, and **14.9–17.2× Shenandoah** (see caveat above regarding sparse 2-slot writes).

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
- **`mixed` @ 5M/s**: Ristretto achieves the **lowest p99.9 of all 7 collectors** (**915.0 µs** vs ZGC 1,152 µs, Parallel 3,104 µs, G1 3,232 µs, Serial 3,648 µs), though ZGC has lower p99.99 (`1,984 µs` vs `2,784 µs`).
- **`reference-array` @ 350k/s**: Ristretto completes 100% of offered arrivals (0 unfinished) with **3,296 µs p99.9 / 5,312 µs p99.99** (**5.69 ms** max response latency) — 13.4× lower p99.9 than ZGC (which drops 15,377 ops), while Serial (`762 µs`), Parallel (`2,144 µs`), and G1 (`2,752 µs`) achieve lower p99.9 on this workload.

### Throughput vs. Tail-Latency Frontier

![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)

### Whole-Process Peak RSS, GC Activity & Max Observed Stalls (Saturation, 64 MiB Heap)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Workload | Ristretto RSS / GCs / Max Mutator Stall* | Serial RSS / Max GC Pause† | Parallel RSS / Max GC Pause† | G1 RSS / Max GC Pause† | ZGC RSS / Max GC Pause† | Shenandoah RSS / Max GC Pause† | Gen Shenandoah RSS / Max GC Pause† |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` | **78.8 MiB** / 0 / **0.29 ms** | 40.8 MiB / 0.000 ms | 40.8 MiB / 0.000 ms | 42.0 MiB / 0.000 ms | 43.0 MiB / 0.000 ms | 43.0 MiB / 0.000 ms | 43.5 MiB / 0.000 ms |
| `allocation` | **101.7 MiB** / 2,513 / **0.28 ms** | 59.3 MiB / 0.404 ms | 62.8 MiB / 2.014 ms | 82.9 MiB / 8.325 ms | 108.5 MiB / 0.018 ms | 104.6 MiB / 2.326 ms | 108.8 MiB / 1.530 ms |
| `roots` | **134.6 MiB** / 1,977 / **3.00 ms** | 60.2 MiB / 0.753 ms | 63.3 MiB / 2.061 ms | 83.3 MiB / 2.784 ms | 108.8 MiB / 0.028 ms | 103.9 MiB / 1.637 ms | 108.3 MiB / 0.609 ms |
| `mixed` | **138.4 MiB** / 7,071 / **3.74 ms** | 102.8 MiB / 4.512 ms | 63.2 MiB / 3.758 ms | 95.1 MiB / 6.964 ms | 108.6 MiB / 0.014 ms | 105.0 MiB / 4.161 ms | 108.9 MiB / 4.044 ms |
| `reference-array` | **149.4 MiB** / 46,741 / **5.06 ms** | 59.7 MiB / 0.453 ms | 62.7 MiB / 3.653 ms | 81.8 MiB / 4.274 ms | 108.5 MiB / 0.028 ms | 104.0 MiB / 6.220 ms | 107.6 MiB / 1.642 ms |

*\* Ristretto has **no global STW rendezvous by design**; this column reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us` median across forks)**: **3.00 ms** on `roots`, **3.74 ms** on `mixed`, and **5.06 ms** on `reference-array` saturation (and **5.69 ms** max scheduled-arrival response on `reference-array` @ 350k/s). This includes per-mutator handshake self-scans, `>90%` occupancy allocation assists, `100%` occupancy `make_room` recovery, and OS scheduling jitter.*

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

WebAssembly targets (`wasm32-wasip3` under `wasmtime 48.0.11 (4a166e807 2026-12-04)`) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, `2` GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`) on the same host (`Apple M3 Max`).

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)

| Workload | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **198,829** | 380,249 | 3,552,987 | 3,625,162 | 3,675,570 | 3,687,869 | 3,593,467 | 3,638,041 |
| `allocation` | **165,817** | 315,082 | 2,674,582 | 2,664,604 | 1,434,271 | 2,656,743 | 2,592,938 | 2,589,791 |
| `roots` | **19,470** | 60,154 | 389,198 | 1,001,473 | 969,637 | 365,129 | 982,618 | 378,953 |
| `mixed` | **157,235** | 296,261 | 2,447,326 | 2,365,004 | 1,027,578 | 2,390,815 | 998,474 | 920,077 |
| `reference-array` | **91,982** | 163,666 | 797,101 | 994,965 | 971,136 | 953,587 | 95,165 | 113,985 |

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)

![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks (unfinished operations shown in parentheses if non-zero):

| Workload @ Rate | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 100,000/s | **43.0 / 85.0** | 74.0 / 161.0 | 5,184.0 / 6,912.0 | 3,264.0 / 4,992.0 | 62.0 / 152.0 | 85.0 / 239.0 | 78.0 / 211.0 | 51.0 / 245.0 |
| `allocation` @ 100,000/s | **386.0 / 680.0** | 94.0 / 165.0 | 1,808.0 / 3,424.0 | 3,360.0 / 4,992.0 | 414.0 / 1,792.0 | 3,840.0 / 5,568.0 | 1,072.0 / 1,808.0 | 59.0 / 194.0 |
| `roots` @ 20,000/s | **140.0 / 633.0** | 2,656.0 / 3,296.0 | 2,304.0 / 3,584.0 | 1,072.0 / 1,936.0 | 329.0 / 1,408.0 | 3,008.0 / 4,736.0 | 84.0 / 528.0 | 1,248.0 / 2,112.0 |
| `mixed` @ 80,000/s | **541.0 / 667.0** | 186.0 / 226.0 | 200.0 / 514.0 | 4,672.0 / 5,504.0 | 20,736 / 22,272 | 70.0 / 458.0 | 891.0 / 1,360.0 | 9,856.0 / 11,392 |
| `reference-array` @ 40,000/s | **306.0 / 492.0** | 118.0 / 202.0 | 1,232.0 / 2,976.0 | 217.0 / 548.0 | 333.0 / 627.0 | 67.0 / 148.0 | 133.0 / 1,088.0 | 1,792.0 / 3,488.0 |

**Key WASM/WASI (`wasm32-wasip3`) takeaways:**
- **Complete `wasm32-wasip3` execution (30/30 WASI runs passed)** with `0` unfinished scheduled operations and cooperative GC active across workloads (`2`–`189` collections/run in saturation).
- **Cooperative single-threaded tail latency (`workers = 0`)**:
  - `allocation` @ 100,000/s: **386.0 µs p99.9 / 680.0 µs p99.99**.
  - `mixed` @ 80,000/s: **541.0 µs p99.9 / 667.0 µs p99.99**.
  - `reference-array` @ 40,000/s: **306.0 µs p99.9 / 492.0 µs p99.99**.
- **Max observed WASI cooperative mutator stalls (`service_max_us`, saturation)**: **0.11–41.28 ms** across all 5 workloads.
- Across all 5 workloads, `wasm-candidate` delivers **32–56%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **99.0–145.8 MiB** (including the Wasmtime runtime).

### WASM/WASI Throughput vs. Tail-Latency & Peak RSS

![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Workload | Ristretto WASI RSS / GCs / Max Stall | Ristretto Native Interp RSS / GCs / Max Stall | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **99.0 MiB** / 2 / 0.11 ms | 60.3 MiB / 0 / 0.07 ms | 36.5 MiB | 36.5 MiB | 36.8 MiB | 38.1 MiB | 38.2 MiB | 38.5 MiB |
| `allocation` | **140.9 MiB** / 9 / 0.69 ms | 88.5 MiB / 23 / 0.05 ms | 55.0 MiB | 57.7 MiB | 76.1 MiB | 100.9 MiB | 98.5 MiB | 100.9 MiB |
| `roots` | **141.6 MiB** / 3 / 41.28 ms | 89.4 MiB / 5 / 3.40 ms | 55.5 MiB | 57.8 MiB | 76.1 MiB | 98.4 MiB | 98.1 MiB | 100.3 MiB |
| `mixed` | **145.8 MiB** / 47 / 0.72 ms | 91.8 MiB / 145 / 0.26 ms | 97.8 MiB | 58.2 MiB | 87.9 MiB | 103.0 MiB | 98.5 MiB | 102.8 MiB |
| `reference-array` | **128.6 MiB** / 189 / 0.80 ms | 107.8 MiB / 1,932 / 0.10 ms | 54.9 MiB | 57.2 MiB | 76.0 MiB | 103.6 MiB | 98.7 MiB | 104.0 MiB |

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
