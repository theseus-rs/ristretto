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
| **Rust Toolchain** | `rustc 1.101.0 (4fe83d837 2026-12-22)` | `rustc 1.101.0 (4fe83d837 2026-12-22)` |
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
- **`2×` heap commit / higher peak RSS tradeoff**: Ristretto's non-compacting Immix `Arena` reserves `2× max_heap_bytes` of virtual address space and retains up to `2× max_heap_bytes` of initialized blocks before `madvise` decommit to avoid repeated OS page faults during rapid block recycling. On a 64 MiB heap, this yields `111.6–153.2 MiB` whole-process peak RSS on allocating workloads (`1.34–1.88×` OpenJDK G1's `81.7–94.4 MiB`, and `1.03–1.42×` ZGC's `96.4–108.5 MiB`).
- **Pause metric comparability**: HotSpot's `-Xlog:gc*` logs **GC-phase global STW pauses** (which halt all mutators globally, omitting safepoint rendezvous time). Ristretto has **no global STW rendezvous by design**, so comparing HotSpot STW logs against a hardcoded `0 ms` for Ristretto would be misleading; instead, Section 1 reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us`)** and Section 2 reports per-kind mutator stalls from `--features pause-recorder`.

---

## 1. Native JIT Comparison: Ristretto Immix JIT vs. All OpenJDK 25 GCs

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![Native Saturation Throughput](results/graphs/throughput_saturation.svg)

| Workload | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) | Ristretto vs G1 | Ristretto vs ZGC |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **25,229,086** | 38,737,948 | 38,506,508 | 38,825,636 | 37,830,422 | 38,557,707 | 38,581,705 | **65.0%** | **66.7%** |
| `allocation` | **22,104,118** | 37,089,049 | 35,935,639 | 29,156,701 | 35,958,136 | 6,722,434 | 5,618,772 | **75.8%** | **61.5%** |
| `roots` | **12,016,922** | 18,321,378 | 18,242,982 | 18,534,536 | 19,166,671 | 4,580,693 | 4,359,275 | **64.8%** | **62.7%** |
| `mixed` | **12,724,221** | 16,766,698 | 15,563,056 | 12,399,619 | 15,411,314 | 2,312,033 | 1,720,959 | **102.6%** | **82.6%** |
| `reference-array` | **1,430,694** | 2,389,742 | 1,780,049 | 1,492,485 | 834,417 | 164,302 | 143,216 | **95.9%** | **171.5%** |

**Key saturation takeaways:**
- On `allocation`, Ristretto reaches **22.10M ops/s** (**75.8% of G1**, **61.5% of ZGC**, **3.29× Shenandoah**, **3.93× Gen Shenandoah**).
- On `roots` (16-node linked-list allocation + traversal with JIT write-barrier elision), Ristretto reaches **12.02M ops/s** (**64.8% of G1**, **62.7% of ZGC**, **2.62× Shenandoah**, **2.76× Gen Shenandoah**).
- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **12.72M ops/s** — **102.6% of G1**, **82.6% of ZGC**, **81.8% of Parallel**, and **5.50×–7.39× Shenandoah / Gen Shenandoah**.
- On `reference-array` (4,097-element sparse LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **1.43M ops/s** — **95.9% of G1**, **171.5% of ZGC**, and **8.71×–9.99× Shenandoah** (see caveat above regarding sparse 2-slot writes).

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![Native Scheduled Arrival p99.9 Latency](results/graphs/latency_p999_scheduled.svg)

![Native Scheduled Arrival p99.99 Latency](results/graphs/latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks. When a collector cannot sustain the offered rate on a 64 MiB heap, unfinished operations are shown in parentheses rather than dropped.

| Workload @ Rate | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 10,000,000/s | **504.0 / 2,208.0** | 695.0 / 2,816.0 | 47.0 / 563.0 | 120.0 / 1,168.0 | 56.0 / 529.0 | 25.0 / 580.0 | 23.0 / 1,072.0 |
| `allocation` @ 10,000,000/s | **27.0 / 487.0** | 328.0 / 1,216.0 | 2,560.0 / 3,936.0 | 2,272.0 / 3,616.0 | 175.0 / 594.0 | 1,851,392 / 1,867,776 (18,523,676 unfin) | 2,326,528 / 2,326,528 (23,229,170 unfin) |
| `roots` @ 5,000,000/s | **163.0 / 928.0** | 1,984.0 / 3,040.0 | 1,104.0 / 2,592.0 | 1,904.0 / 3,520.0 | 102.0 / 188.0 | 532,480 / 532,480 (2,079,749 unfin) | 811,008 / 819,200 (4,050,099 unfin) |
| `mixed` @ 5,000,000/s | **52.0 / 509.0** | 3,360.0 / 3,648.0 | 2,784.0 / 3,968.0 | 1,360.0 / 2,976.0 | 758.0 / 2,976.0 | 2,785,280 / 2,785,280 (13,874,876 unfin) | 3,440,640 / 3,440,640 (17,181,796 unfin) |
| `reference-array` @ 350,000/s | **2,720.0 / 3,328.0** | 1,104.0 / 2,624.0 | 678.0 / 2,624.0 | 540.0 / 3,168.0 | 2,080.0 / 2,624.0 | 2,686,976 / 2,686,976 (931,711 unfin) | 2,981,888 / 3,014,656 (1,045,865 unfin) |

**Key tail-latency takeaways:**
- **`control` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **504.0 µs p99.9 / 2,208.0 µs p99.99** — G1 120.0 µs, ZGC 56.0 µs.
- **`allocation` @ 10,000,000/s**: Ristretto completes 100% of offered arrivals at **27.0 µs p99.9 / 487.0 µs p99.99** — **84.1× lower p99.9 than G1** (2,272.0 µs), **6.48× lower than ZGC** (175.0 µs), **12.1× lower than Serial** and **94.8× lower than Parallel**.
- **`roots` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **163.0 µs p99.9 / 928.0 µs p99.99** — **11.7× lower p99.9 than G1** (1,904.0 µs), ZGC 102.0 µs, **12.2× lower than Serial** and **6.77× lower than Parallel**.
- **`mixed` @ 5,000,000/s**: Ristretto completes 100% of offered arrivals at **52.0 µs p99.9 / 509.0 µs p99.99** — **26.2× lower p99.9 than G1** (1,360.0 µs), **14.6× lower than ZGC** (758.0 µs), **64.6× lower than Serial** and **53.5× lower than Parallel**.
- **`reference-array` @ 350,000/s**: Ristretto completes 100% of offered arrivals at **2,720.0 µs p99.9 / 3,328.0 µs p99.99** — G1 540.0 µs, ZGC 2,080.0 µs.

### Throughput vs. Tail-Latency Frontier

![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)

### Whole-Process Peak RSS, GC Activity & Max Observed Stalls (Saturation, 64 MiB Heap)

![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)

| Workload | Ristretto RSS / GCs / Max Mutator Stall* | Serial RSS / Max GC Pause† | Parallel RSS / Max GC Pause† | G1 RSS / Max GC Pause† | ZGC RSS / Max GC Pause† | Shenandoah RSS / Max GC Pause† | Gen Shenandoah RSS / Max GC Pause† |
|---|---:|---:|---:|---:|---:|---:|---:|
| `control` | **70.2 MiB** / 0 / **0.17 ms** | 40.9 MiB / 0.000 ms | 41.2 MiB / 0.000 ms | 42.1 MiB / 0.000 ms | 43.4 MiB / 0.000 ms | 43.3 MiB / 0.000 ms | 43.7 MiB / 0.000 ms |
| `allocation` | **111.6 MiB** / 1,670 / **0.19 ms** | 59.4 MiB / 0.502 ms | 62.3 MiB / 0.713 ms | 83.2 MiB / 1.024 ms | 108.3 MiB / 0.030 ms | 103.9 MiB / 0.133 ms | 109.1 MiB / 1.324 ms |
| `roots` | **132.8 MiB** / 1,668 / **2.17 ms** | 60.4 MiB / 1.012 ms | 63.3 MiB / 1.306 ms | 83.6 MiB / 1.385 ms | 96.4 MiB / 0.025 ms | 104.8 MiB / 0.114 ms | 108.3 MiB / 0.165 ms |
| `mixed` | **127.2 MiB** / 4,416 / **0.41 ms** | 102.0 MiB / 3.639 ms | 63.0 MiB / 1.815 ms | 94.4 MiB / 2.735 ms | 108.5 MiB / 0.028 ms | 104.5 MiB / 3.715 ms | 109.3 MiB / 2.070 ms |
| `reference-array` | **153.2 MiB** / 15,962 / **2.98 ms** | 59.4 MiB / 0.428 ms | 62.7 MiB / 3.113 ms | 81.7 MiB / 1.786 ms | 108.2 MiB / 0.027 ms | 103.2 MiB / 3.828 ms | 107.7 MiB / 1.441 ms |

*\* Ristretto has **no global STW rendezvous by design**; this column reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us` median across forks)**: **2.17 ms** on `roots`, **0.41 ms** on `mixed`, and **2.98 ms** on `reference-array` saturation (and **3.63 ms** max scheduled-arrival response on `reference-array` @ 350k/s). This includes per-mutator handshake self-scans, proportional allocation assists, `100%` occupancy `make_room` recovery, and OS scheduling jitter.*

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
| `allocation` | 5 | 993 | 1,474 | 2,948 (817 ns / 26.4 µs) | 0 | 0 | 0.12 ms | 0 | `True` |
| `roots` | 5 | 968 | 1,435 | 2,869 (913 ns / 1.6 µs) | 38 (3.01 ms / 3.01 ms) | 0 | 0.85 ms | 0 | `True` |
| `mixed` | 5 | 2,625 | 3,773 | 7,546 (844 ns / 13.0 µs) | 0 | 0 | 0.23 ms | 0 | `True` |
| `reference-array` | 5 | 9,565 | 13,553 | 27,104 (656 ns / 25.1 µs) | 3 (936.3 µs / 936.3 µs) | 38 (4.57 ms / 4.57 ms) | 7.03 ms | 0 | `True` |
| `multi-thread` | 5 | 682 | 954 | 7,621 (1.6 µs / 1.11 ms) | 40,850 (3.43 ms / 18.67 ms) | 862 (67.17 ms / 149.62 ms) | 58.66 ms | 0 | `True` |
| `fragmentation` | 5 | 2,258 | 3,136 | 6,271 (981 ns / 24.7 µs) | 72 (1.27 ms / 1.27 ms) | 72 (13.76 ms / 13.76 ms) | 6.33 ms | 0 | `True` |
| **Total** | **30** | **17,091** | **24,325** | **54,359** | **40,963** | **972** | — | **0** | **`True`** |

*Per-kind stall columns cover the full instrumented collector lifetime (including warmup and teardown, e.g., any warmup `make_room_recovery`), while `Max Op service_max` covers the measured Java window.*

---

## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison

WebAssembly targets (`wasm32-wasip3` under `wasmtime 51.0.0 (32656dc48 2026-11-20)`) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, `2` GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`) on the same host (`Intel(R) Core(TM) i9-14900`).

### Saturation Throughput (`rate = 0`, ops/sec — higher is better)

![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)

| Workload | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **643,961** | 1,461,030 | 5,683,868 | 5,700,837 | 5,999,786 | 5,787,400 | 5,826,482 | 5,922,066 |
| `allocation` | **527,962** | 1,132,164 | 4,420,890 | 4,381,488 | 4,524,134 | 4,381,710 | 4,271,048 | 4,431,915 |
| `roots` | **165,379** | 275,761 | 1,596,664 | 1,584,882 | 1,653,348 | 1,595,773 | 1,577,401 | 1,549,713 |
| `mixed` | **479,497** | 1,065,057 | 3,513,710 | 3,555,578 | 3,468,736 | 3,481,680 | 1,209,401 | 972,093 |
| `reference-array` | **178,337** | 314,029 | 1,558,976 | 1,404,846 | 1,137,816 | 670,641 | 133,420 | 126,328 |

### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)

![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)

![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)

Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks (`0` unfinished across all 8 runtimes and all 5 workloads) (unfinished operations shown in parentheses if non-zero):

| Workload @ Rate | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` @ 100,000/s | **4.0 / 72.0** | 4.0 / 71.0 | 3.0 / 72.0 | 3.0 / 71.0 | 28.0 / 1,392.0 | 3.0 / 48.0 | 3.0 / 7.0 | 3.0 / 71.0 |
| `allocation` @ 100,000/s | **7.0 / 88.0** | 5.0 / 68.0 | 3.0 / 249.0 | 72.0 / 967.0 | 4.0 / 277.0 | 13.0 / 115.0 | 3.0 / 93.0 | 3.0 / 77.0 |
| `roots` @ 20,000/s | **18.0 / 96.0** | 13.0 / 104.0 | 4.0 / 368.0 | 8.0 / 424.0 | 4.0 / 408.0 | 4.0 / 93.0 | 4.0 / 25.0 | 4.0 / 23.0 |
| `mixed` @ 80,000/s | **37.0 / 101.0** | 23.0 / 70.0 | 298.0 / 515.0 | 327.0 / 492.0 | 52.0 / 393.0 | 61.0 / 174.0 | 30.0 / 158.0 | 36.0 / 142.0 |
| `reference-array` @ 40,000/s | **40.0 / 153.0** | 29.0 / 103.0 | 199.0 / 279.0 | 421.0 / 689.0 | 307.0 / 727.0 | 97.0 / 193.0 | 162.0 / 974.0 | 66.0 / 166.0 |

**Key WASM/WASI (`wasm32-wasip3`) takeaways:**
- **Complete `wasm32-wasip3` execution (30/30 WASI runs passed)** with `0` unfinished scheduled operations and cooperative GC active across allocating workloads (`15`–`522` collections/run in saturation).
- **Cooperative single-threaded tail latency (`workers = 0`)**:
  - `allocation` @ 100,000/s: **7.0 µs p99.9 / 88.0 µs p99.99**.
  - `mixed` @ 80,000/s: **37.0 µs p99.9 / 101.0 µs p99.99**.
  - `reference-array` @ 40,000/s: **40.0 µs p99.9 / 153.0 µs p99.99**.
- **Max observed WASI cooperative mutator stalls (`service_max_us`, saturation)**: **0.16–0.24 ms** across all 5 workloads.
- Across all 5 workloads, `wasm-candidate` delivers **44–60%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **121.2–168.1 MiB** (including the Wasmtime runtime).

### WASM/WASI Throughput vs. Tail-Latency & Peak RSS

![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)

![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)

| Workload | Ristretto WASI RSS / GCs / Max Stall | Ristretto Native Interp RSS / GCs / Max Stall | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `control` | **121.3 MiB** / 2 / 0.16 ms | 50.2 MiB / 0 / 0.16 ms | 35.2 MiB | 35.3 MiB | 36.1 MiB | 37.1 MiB | 37.7 MiB | 38.1 MiB |
| `allocation` | **125.2 MiB** / 39 / 0.23 ms | 77.9 MiB / 161 / 0.17 ms | 53.8 MiB | 56.8 MiB | 77.1 MiB | 99.7 MiB | 98.1 MiB | 101.9 MiB |
| `roots` | **126.0 MiB** / 15 / 0.24 ms | 84.4 MiB / 47 / 0.17 ms | 54.3 MiB | 57.3 MiB | 75.7 MiB | 100.2 MiB | 97.9 MiB | 99.9 MiB |
| `mixed` | **168.1 MiB** / 167 / 0.17 ms | 121.5 MiB / 451 / 0.15 ms | 96.8 MiB | 58.6 MiB | 88.3 MiB | 99.5 MiB | 98.9 MiB | 102.3 MiB |
| `reference-array` | **121.2 MiB** / 522 / 0.20 ms | 122.1 MiB / 2,454 / 1.43 ms | 53.5 MiB | 56.5 MiB | 75.1 MiB | 101.2 MiB | 97.3 MiB | 101.6 MiB |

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
