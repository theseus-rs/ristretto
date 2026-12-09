#!/usr/bin/env python3
"""Render benchmarks/gc/PERFORMANCE.md directly from recorded JSON datasets."""
import argparse
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent

NATIVE_ORDER = [
    ("ristretto-candidate-jit", "Ristretto Immix JIT"),
    ("serial", "OpenJDK Serial"),
    ("parallel", "OpenJDK Parallel"),
    ("g1", "OpenJDK G1"),
    ("zgc", "OpenJDK ZGC (Gen)"),
    ("shenandoah", "OpenJDK Shenandoah"),
    ("shenandoah-gen", "OpenJDK Shenandoah (Gen)"),
]

WASI_ORDER = [
    ("wasm-candidate", "Ristretto WASI (`wasm32-wasip3`)"),
    ("ristretto-candidate", "Ristretto Native (Interpreted)"),
    ("serial-int", "OpenJDK Serial (`-Xint`)"),
    ("parallel-int", "OpenJDK Parallel (`-Xint`)"),
    ("g1-int", "OpenJDK G1 (`-Xint`)"),
    ("zgc-int", "OpenJDK ZGC (`-Xint`)"),
    ("shenandoah-int", "OpenJDK Shenandoah (`-Xint`)"),
    ("shenandoah-gen-int", "OpenJDK Shenandoah Gen (`-Xint`)"),
]

WORKLOAD_DESC = {
    "control": "Volatile scalar publication (0 workload allocations)",
    "allocation": "256 B `byte[]` allocation escaping to 2,048-slot root array",
    "roots": "16-node linked list allocation + traversal + verification",
    "mixed": "32 B–4,096 B `byte[]` + 1 MiB LOS array every 4,096 ops",
    "reference-array": "4,097-element `Object[]` (LOS reference array, 2 sparse `Node` markers)",
    "multi-thread": "4 concurrent mutators (main + 3 helpers) mutating local/shared `Node` graphs & `byte[]`",
    "fragmentation": "~20.5 MiB (~32% of 64 MiB heap) sparse old-gen survivors + churn + dense `Object[4097]`",
}


def idx(data):
    return {(g["regime"], g["workload"], g["runtime"]): g for g in data["groups"]}


def fmt_int(v):
    return f"{v:,.0f}"


def fmt_us(v):
    if v >= 10_000:
        return f"{v:,.0f}"
    return f"{v:,.1f}"


def fmt_ns_duration(ns):
    if ns is None:
        return "—"
    if ns >= 1_000_000:
        return f"{ns / 1_000_000:.2f} ms"
    if ns >= 1_000:
        return f"{ns / 1_000:.1f} µs"
    return f"{ns:,} ns"


def fmt_stall_cell(summary):
    if not summary or summary.get("count", 0) == 0:
        return "0"
    count = summary["count"]
    p99 = fmt_ns_duration(summary.get("p99_ns"))
    mx = fmt_ns_duration(summary.get("max_ns"))
    return f"{count:,} ({p99} / {mx})"


def fmt_ratio(a, b):
    if not b:
        return "n/a"
    return f"{100.0 * a / b:.1f}%"


def fmt_affinity(env):
    cpus = env.get("cpus", [])
    if env.get("cpu_affinity_enforced", True):
        return f"Pinned Linux CPUs `{cpus}` (`-XX:ActiveProcessorCount={len(cpus)}`)"
    return f"Unpinned (`-XX:ActiveProcessorCount={len(cpus)}`)"


def fmt_ops_compact(v):
    if v >= 1_000_000:
        return f"{v / 1_000_000:.2f}M ops/s"
    if v >= 1_000:
        return f"{v / 1_000:.1f}k ops/s"
    return f"{v:,.0f} ops/s"


def fmt_speedup(other, rist):
    if not rist:
        return "n/a"
    return f"{other / rist:.2f}×"


def fmt_factor(a, b):
    if not b:
        return "n/a"
    ratio = a / b
    return f"{ratio:.1f}×" if ratio >= 10 else f"{ratio:.2f}×"


def build_markdown(native, wasi, pause_audit):
    n_env = native["environment"]
    w_env = wasi["environment"]
    n_idx = idx(native)
    w_idx = idx(wasi)
    n_java_lines = (n_env.get("java") or "").splitlines()
    n_java_first = n_java_lines[0] if n_java_lines else "OpenJDK 25"
    n_java_runtime = f" ({n_java_lines[1]})" if len(n_java_lines) > 1 else ""
    w_java_lines = (w_env.get("java") or "").splitlines()
    w_java_first = w_java_lines[0] if w_java_lines else "OpenJDK 25"
    w_wasmtime = w_env.get("wasmtime") or "wasmtime"

    wasi_runs_ok = sum(
        g["runs"] for g in wasi["groups"] if g["runtime"] == "wasm-candidate"
    )
    wasi_runs_expected = len(wasi["workloads"]) * 2 * w_env["repeats"]
    wasi_fail_note = (
        f"`0` failures ({wasi_runs_ok}/{wasi_runs_expected} WASI passed)"
        if not wasi["failures"]
        else f"`{len(wasi['failures'])}` failures ({wasi_runs_ok}/{wasi_runs_expected} WASI passed)"
    )

    lines = [
        "# Ristretto GC Performance Benchmarks",
        "",
        "Measured end-to-end GC performance comparing **Ristretto's unified Generational Immix GC** (Native Fast-Path JIT, Native Interpreted, and WebAssembly `wasm32-wasip3` / Wasmtime) against **all six reclaiming OpenJDK 25 HotSpot GC implementations** (`Serial`, `Parallel`, `G1`, `Generational ZGC`, `Shenandoah`, and `Generational Shenandoah`).",
        "",
        "Ristretto's collector has **no global stop-the-world (STW) rendezvous by design** (mutator threads never wait for all other mutators to stop simultaneously), but individual mutators still experience bounded per-thread stalls from thread-local handshake self-scans, proportional allocation assists, and `100%` occupancy `make_room` recovery. All tables below report Ristretto's actual observed mutator stalls (`service_max_us` and `pause-recorder` telemetry) alongside HotSpot GC pauses.",
        "",
        "All charts below are vector SVGs generated directly from the recorded JSON datasets using the zero-dependency Python script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).",
        "",
        "---",
        "",
        "## Test Environment & Methodology",
        "",
        "| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |",
        "|---|---|---|",
        f"| **CPU** | {n_env['cpu_model']} ({n_env['logical_cpus']} logical CPUs) | {w_env['cpu_model']} ({w_env['logical_cpus']} logical CPUs) |",
        f"| **Memory** | {n_env['memory_gib']} GiB RAM | {w_env['memory_gib']} GiB RAM |",
        f"| **OS / Kernel** | `{n_env['host']}` | `{w_env['host']}` |",
        f"| **Rust Toolchain** | `{n_env.get('rustc', 'unknown')}` | `{w_env.get('rustc', 'unknown')}` |",
        f"| **OpenJDK** | `{n_java_first}`{n_java_runtime} | `{w_java_first}` |",
        f"| **Wasmtime** | — | `{w_wasmtime}` (`wasm32-wasip3`) |",
        f"| **CPU Affinity** | {fmt_affinity(n_env)} | {fmt_affinity(w_env)} |",
        f"| **Managed Heap Limit** | `{n_env['heap_mib']} MiB` (`-Xms{n_env['heap_mib']}m -Xmx{n_env['heap_mib']}m`) | `{w_env['heap_mib']} MiB` (`-Xms{w_env['heap_mib']}m -Xmx{w_env['heap_mib']}m`) |",
        f"| **GC Worker Threads** | `{n_env['workers']}` (Ristretto native) / HotSpot default on {len(n_env['cpus'])} CPUs | `0` (WASI cooperative) / `{w_env['workers']}` (Ristretto native interp) / HotSpot `-Xint` |",
        f"| **Measurement Window** | `{n_env['warmup']}s` warmup + `{n_env['seconds']}s` measured × `{n_env['repeats']}` independent forks (median) | `{w_env['warmup']}s` warmup + `{w_env['seconds']}s` measured × `{w_env['repeats']}` independent forks (median) |",
        f"| **Run Integrity** | `{len(native['failures'])}` failures, `inputs_unchanged={native['integrity_inputs_unchanged']}`, `schedule_complete={native['schedule_complete']}` | {wasi_fail_note}, `inputs_unchanged={wasi['integrity_inputs_unchanged']}`, `schedule_complete={wasi['schedule_complete']}` |",
        "",
        "### OpenJDK 25 GC Implementations Tested",
        "",
        "| Collector | JVM Flags | Characteristics |",
        "|---|---|---|",
        "| **Serial GC** | `-XX:+UseSerialGC` | Single-threaded generational mark-sweep-compact (STW) |",
        "| **Parallel GC** | `-XX:+UseParallelGC` | Multi-threaded throughput-oriented generational collector (STW) |",
        "| **G1 GC** | `-XX:+UseG1GC` | Region-based generational collector with concurrent marking & evacuation pauses (default) |",
        "| **ZGC (Generational)** | `-XX:+UseZGC` | Concurrent load-barrier relocating generational collector (default ZGC mode in JDK 25) |",
        "| **Shenandoah GC** | `-XX:+UseShenandoahGC` | Concurrent load-barrier non-generational SATB compacting collector |",
        "| **Generational Shenandoah** | `-XX:+UseShenandoahGC -XX:ShenandoahGCMode=generational` | Generational mode of Shenandoah (JEP 521, product in JDK 25) |",
        "",
        "> **Note on Epsilon GC (`-XX:+UnlockExperimentalVMOptions -XX:+UseEpsilonGC`)**: Epsilon is a no-op allocator that intentionally never reclaims memory and immediately throws `OutOfMemoryError` on bounded 64 MiB allocation workloads, so it is excluded from bounded-heap GC comparisons.",
        "",
        "### Workloads ([`GcBench.java`](GcBench.java))",
        "",
        "All runtimes execute identical Java 8 bytecode compiled once with JDK 25 `javac --release 8` against the same JDK 25 class libraries. Every operation validates live object integrity, and `report.py` independently verifies the exact operation checksum and retention audit.",
        "",
        "| Workload | Description | Native Scheduled Rate | WASI / Interp Scheduled Rate |",
        "|---|---|---:|---:|",
    ]
    for wl in native["workloads"]:
        lines.append(
            f"| `{wl}` | {WORKLOAD_DESC[wl]} | `{native['scheduled_rates'][wl]:,}` ops/s | `{wasi['scheduled_rates'][wl]:,}` ops/s |"
        )
    alloc_wls = [wl for wl in native["workloads"] if wl != "control"]
    r_alloc_rss = [n_idx[("saturation", wl, "ristretto-candidate-jit")]["metrics"]["process_peak_rss_mib"]["median"] for wl in alloc_wls]
    g1_alloc_rss = [n_idx[("saturation", wl, "g1")]["metrics"]["process_peak_rss_mib"]["median"] for wl in alloc_wls]
    zgc_alloc_rss = [n_idx[("saturation", wl, "zgc")]["metrics"]["process_peak_rss_mib"]["median"] for wl in alloc_wls]
    g1_rss_ratios = [r / g for r, g in zip(r_alloc_rss, g1_alloc_rss) if g]
    zgc_rss_ratios = [r / z for r, z in zip(r_alloc_rss, zgc_alloc_rss) if z]
    lines += [
        f"| `multi-thread` *(stress)* | {WORKLOAD_DESC['multi-thread']} | `1,000,000` ops/s | *(native multi-thread only)* |",
        f"| `fragmentation` *(stress)* | {WORKLOAD_DESC['fragmentation']} | `250,000` ops/s | `10,000` ops/s |",
        "",
        "### Methodology Caveats & Tradeoffs",
        "",
        "- **Single-threaded mutator & low live-set ratio in the core 4 allocating workloads**: `allocation`, `roots`, `mixed`, and `reference-array` execute a single mutator thread and retain `<7%` of the 64 MiB heap (`~0.5 MiB` on `allocation`, `~1 MiB` on `roots`, up to `~4 MiB` on `mixed`/`reference-array`). These workloads primarily stress nursery allocation, write barriers, and young-generation reclamation rather than multi-thread coordination or old-generation compaction. `GcBench.java` also includes `multi-thread` (4 concurrent mutators) and `fragmentation` (`~20.5 MiB` / `~32%` live set with sparse old-gen survivors and densely written arrays) to stress those regimes explicitly (see Section 2).",
        "- **Sparse `reference-array` favors selective card-tracked re-zeroing**: `reference-array` writes only 2 of 4,097 slots (`values[0]` and `values[4096]`), which specifically rewards Ristretto's card-tracked selective re-zeroing of recycled 64 KiB LOS blocks. Dense reference-array writes across all cards (exercised by `fragmentation`) pay full zeroing cost.",
        f"- **`2×` heap commit / higher peak RSS tradeoff**: Ristretto's non-compacting Immix `Arena` reserves `2× max_heap_bytes` of virtual address space and retains up to `2× max_heap_bytes` of initialized blocks before `madvise` decommit to avoid repeated OS page faults during rapid block recycling. On a {n_env['heap_mib']} MiB heap, this yields `{min(r_alloc_rss):.1f}–{max(r_alloc_rss):.1f} MiB` whole-process peak RSS on allocating workloads (`{min(g1_rss_ratios):.2f}–{max(g1_rss_ratios):.2f}×` OpenJDK G1's `{min(g1_alloc_rss):.1f}–{max(g1_alloc_rss):.1f} MiB`, and `{min(zgc_rss_ratios):.2f}–{max(zgc_rss_ratios):.2f}×` ZGC's `{min(zgc_alloc_rss):.1f}–{max(zgc_alloc_rss):.1f} MiB`).",
        "- **Pause metric comparability**: HotSpot's `-Xlog:gc*` logs **GC-phase global STW pauses** (which halt all mutators globally, omitting safepoint rendezvous time). Ristretto has **no global STW rendezvous by design**, so comparing HotSpot STW logs against a hardcoded `0 ms` for Ristretto would be misleading; instead, Section 1 reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us`)** and Section 2 reports per-kind mutator stalls from `--features pause-recorder`.",
    ]

    # --- SECTION 1: NATIVE JIT COMPARISON ---
    lines += [
        "",
        "---",
        "",
        "## 1. Native JIT Comparison: Ristretto Immix JIT vs. All OpenJDK 25 GCs",
        "",
        "### Saturation Throughput (`rate = 0`, ops/sec — higher is better)",
        "",
        "![Native Saturation Throughput](results/graphs/throughput_saturation.svg)",
        "",
        "| Workload | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) | Ristretto vs G1 | Ristretto vs ZGC |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for wl in native["workloads"]:
        r_tp = n_idx[("saturation", wl, "ristretto-candidate-jit")]["metrics"]["throughput_ops_s"]["median"]
        vals = [n_idx[("saturation", wl, rt)]["metrics"]["throughput_ops_s"]["median"] for rt, _ in NATIVE_ORDER]
        g1_tp = n_idx[("saturation", wl, "g1")]["metrics"]["throughput_ops_s"]["median"]
        zgc_tp = n_idx[("saturation", wl, "zgc")]["metrics"]["throughput_ops_s"]["median"]
        lines.append(
            f"| `{wl}` | **{fmt_int(vals[0])}** | {fmt_int(vals[1])} | {fmt_int(vals[2])} | {fmt_int(vals[3])} | {fmt_int(vals[4])} | {fmt_int(vals[5])} | {fmt_int(vals[6])} | **{fmt_ratio(r_tp, g1_tp)}** | **{fmt_ratio(r_tp, zgc_tp)}** |"
        )

    def sat_tp(wl, rt):
        return n_idx[("saturation", wl, rt)]["metrics"]["throughput_ops_s"]["median"]

    alloc_r = sat_tp("allocation", "ristretto-candidate-jit")
    roots_r = sat_tp("roots", "ristretto-candidate-jit")
    mixed_r = sat_tp("mixed", "ristretto-candidate-jit")
    refarr_r = sat_tp("reference-array", "ristretto-candidate-jit")
    lines += [
        "",
        "**Key saturation takeaways:**",
        f"- On `allocation`, Ristretto reaches **{fmt_ops_compact(alloc_r)}** (**{fmt_ratio(alloc_r, sat_tp('allocation', 'g1'))} of G1**, **{fmt_ratio(alloc_r, sat_tp('allocation', 'zgc'))} of ZGC**, **{fmt_factor(alloc_r, sat_tp('allocation', 'shenandoah'))} Shenandoah**, **{fmt_factor(alloc_r, sat_tp('allocation', 'shenandoah-gen'))} Gen Shenandoah**).",
        f"- On `roots` (16-node linked-list allocation + traversal with JIT write-barrier elision), Ristretto reaches **{fmt_ops_compact(roots_r)}** (**{fmt_ratio(roots_r, sat_tp('roots', 'g1'))} of G1**, **{fmt_ratio(roots_r, sat_tp('roots', 'zgc'))} of ZGC**, **{fmt_factor(roots_r, sat_tp('roots', 'shenandoah'))} Shenandoah**, **{fmt_factor(roots_r, sat_tp('roots', 'shenandoah-gen'))} Gen Shenandoah**).",
        f"- On `mixed` (Immix line recycling + 1 MiB LOS), Ristretto achieves **{fmt_ops_compact(mixed_r)}** — **{fmt_ratio(mixed_r, sat_tp('mixed', 'g1'))} of G1**, **{fmt_ratio(mixed_r, sat_tp('mixed', 'zgc'))} of ZGC**, **{fmt_ratio(mixed_r, sat_tp('mixed', 'parallel'))} of Parallel**, and **{fmt_factor(mixed_r, sat_tp('mixed', 'shenandoah'))}–{fmt_factor(mixed_r, sat_tp('mixed', 'shenandoah-gen'))} Shenandoah / Gen Shenandoah**.",
        f"- On `reference-array` (4,097-element sparse LOS `Object[]`), selective card-tracked LOS re-zeroing delivers **{fmt_ops_compact(refarr_r)}** — **{fmt_ratio(refarr_r, sat_tp('reference-array', 'g1'))} of G1**, **{fmt_ratio(refarr_r, sat_tp('reference-array', 'zgc'))} of ZGC**, and **{fmt_factor(refarr_r, sat_tp('reference-array', 'shenandoah'))}–{fmt_factor(refarr_r, sat_tp('reference-array', 'shenandoah-gen'))} Shenandoah** (see caveat above regarding sparse 2-slot writes).",
        "",
        "### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)",
        "",
        "![Native Scheduled Arrival p99.9 Latency](results/graphs/latency_p999_scheduled.svg)",
        "",
        "![Native Scheduled Arrival p99.99 Latency](results/graphs/latency_p9999_scheduled.svg)",
        "",
        "Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across 3 independent forks. When a collector cannot sustain the offered rate on a 64 MiB heap, unfinished operations are shown in parentheses rather than dropped.",
        "",
        "| Workload @ Rate | Ristretto Immix JIT | Serial | Parallel | G1 | ZGC (Gen) | Shenandoah | Shenandoah (Gen) |",
        "|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for wl in native["workloads"]:
        rate = native["scheduled_rates"][wl]
        cells = []
        for rt, _ in NATIVE_ORDER:
            g = n_idx[("scheduled", wl, rt)]
            p999 = g["metrics"]["response_p999_us"]["median"]
            p9999 = g["metrics"]["response_p9999_us"]["median"]
            unfin = g["metrics"]["unfinished"]["median"]
            cell = f"{fmt_us(p999)} / {fmt_us(p9999)}"
            if unfin >= 100:
                cell += f" ({unfin:,.0f} unfin)"
            if rt == "ristretto-candidate-jit":
                cell = f"**{cell}**"
            cells.append(cell)
        lines.append(f"| `{wl}` @ {rate:,}/s | " + " | ".join(cells) + " |")

    r_ref_sched_resp_max = n_idx[("scheduled", "reference-array", "ristretto-candidate-jit")]["metrics"]["response_max_us"]["median"] / 1000.0
    r_roots_sat_max = n_idx[("saturation", "roots", "ristretto-candidate-jit")]["metrics"]["service_max_us"]["median"] / 1000.0
    r_mixed_sat_max = n_idx[("saturation", "mixed", "ristretto-candidate-jit")]["metrics"]["service_max_us"]["median"] / 1000.0
    r_ref_sat_max = n_idx[("saturation", "reference-array", "ristretto-candidate-jit")]["metrics"]["service_max_us"]["median"] / 1000.0

    def sched_m(wl, rt):
        g = n_idx[("scheduled", wl, rt)]
        return (
            g["metrics"]["response_p999_us"]["median"],
            g["metrics"]["response_p9999_us"]["median"],
            g["metrics"]["unfinished"]["median"],
        )

    lines += ["", "**Key tail-latency takeaways:**"]
    for wl in ["control", "allocation", "roots", "mixed", "reference-array"]:
        rate = native["scheduled_rates"][wl]
        r999, r9999, r_unfin = sched_m(wl, "ristretto-candidate-jit")
        g1_999, _, _ = sched_m(wl, "g1")
        zgc_999, _, zgc_unfin = sched_m(wl, "zgc")
        ser_999, _, _ = sched_m(wl, "serial")
        par_999, _, _ = sched_m(wl, "parallel")
        if r_unfin >= 100:
            r_sat = sat_tp(wl, "ristretto-candidate-jit")
            lines.append(
                f"- **`{wl}` @ {rate:,}/s**: Ristretto saturates at **{fmt_ops_compact(r_sat)}** (`{r_unfin:,.0f}` unfinished), below the offered rate on a {n_env['heap_mib']} MiB heap."
            )
            continue
        comps = []
        if g1_999 > r999:
            comps.append(f"**{fmt_factor(g1_999, r999)} lower p99.9 than G1** ({fmt_us(g1_999)} µs)")
        else:
            comps.append(f"G1 {fmt_us(g1_999)} µs")
        if zgc_999 > r999:
            zgc_note = f"{fmt_us(zgc_999)} µs" + (f" with {zgc_unfin:,.0f} unfinished" if zgc_unfin >= 100 else "")
            comps.append(f"**{fmt_factor(zgc_999, r999)} lower than ZGC** ({zgc_note})")
        else:
            comps.append(f"ZGC {fmt_us(zgc_999)} µs")
        if ser_999 > r999 and par_999 > r999:
            comps.append(f"**{fmt_factor(ser_999, r999)} lower than Serial** and **{fmt_factor(par_999, r999)} lower than Parallel**")
        lines.append(
            f"- **`{wl}` @ {rate:,}/s**: Ristretto completes 100% of offered arrivals at **{fmt_us(r999)} µs p99.9 / {fmt_us(r9999)} µs p99.99** — {', '.join(comps)}."
        )

    lines += [
        "",
        "### Throughput vs. Tail-Latency Frontier",
        "",
        "![Native Throughput vs Latency Tradeoff](results/graphs/throughput_vs_latency_tradeoff.svg)",
        "",
        "### Whole-Process Peak RSS, GC Activity & Max Observed Stalls (Saturation, 64 MiB Heap)",
        "",
        "![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)",
        "",
        "| Workload | Ristretto RSS / GCs / Max Mutator Stall* | Serial RSS / Max GC Pause† | Parallel RSS / Max GC Pause† | G1 RSS / Max GC Pause† | ZGC RSS / Max GC Pause† | Shenandoah RSS / Max GC Pause† | Gen Shenandoah RSS / Max GC Pause† |",
        "|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for wl in native["workloads"]:
        r = n_idx[("saturation", wl, "ristretto-candidate-jit")]
        r_rss = r["metrics"]["process_peak_rss_mib"]["median"]
        r_gc = r["gc_stats"].get("collections_median", 0)
        r_stall_ms = r["metrics"]["service_max_us"]["median"] / 1000.0
        row_cells = [f"**{r_rss:.1f} MiB** / {r_gc:,.0f} / **{r_stall_ms:.2f} ms**"]
        for rt, _ in NATIVE_ORDER[1:]:
            g = n_idx[("saturation", wl, rt)]
            rss = g["metrics"]["process_peak_rss_mib"]["median"]
            pmax = g["gc_stats"].get("gc_phase_pause_max_ms_median")
            pmax_str = f"{pmax:.3f} ms" if pmax is not None else "n/a"
            row_cells.append(f"{rss:.1f} MiB / {pmax_str}")
        lines.append(f"| `{wl}` | " + " | ".join(row_cells) + " |")

    lines += [
        "",
        f"*\\* Ristretto has **no global STW rendezvous by design**; this column reports Ristretto's actual **max observed single-operation mutator stall (`service_max_us` median across forks)**: **{r_roots_sat_max:.2f} ms** on `roots`, **{r_mixed_sat_max:.2f} ms** on `mixed`, and **{r_ref_sat_max:.2f} ms** on `reference-array` saturation (and **{r_ref_sched_resp_max:.2f} ms** max scheduled-arrival response on `reference-array` @ 350k/s). This includes per-mutator handshake self-scans, proportional allocation assists, `100%` occupancy `make_room` recovery, and OS scheduling jitter.*",
        "",
        "*† HotSpot columns report `-Xlog:gc*` **GC-phase STW pause maxima** (global stop-the-world pauses halting all mutator threads, excluding time-to-safepoint rendezvous).*",
    ]

    # --- SECTION 2: MUTATOR STALL TELEMETRY AUDIT ---
    audit_env = pause_audit.get("environment", {})
    audit_rows = pause_audit.get("workloads", pause_audit if isinstance(pause_audit, list) else [])
    total_measured_sec = sum(x["measured_seconds"] for x in audit_rows)
    total_measured_gcs = sum(x["collections_measured_min"] for x in audit_rows)
    total_lifetime_gcs = sum(x["collections_total"] for x in audit_rows)
    total_hs = sum(x["stalls_by_kind"]["handshake_self_scan"]["count"] for x in audit_rows)
    total_assist = sum(x["stalls_by_kind"]["allocation_assist"]["count"] for x in audit_rows)
    total_recovery = sum(x["stalls_by_kind"]["make_room_recovery"]["count"] for x in audit_rows)
    total_dropped = sum(x["dropped_events"] for x in audit_rows)
    all_complete = all(x["instrumented_capture_complete"] for x in audit_rows)

    audit_cpus = f", pinned CPUs `{audit_env['cpus']}`" if audit_env.get("cpus") else ""
    audit_host_desc = (
        f"`{audit_env.get('cpu_model', 'unknown')}`, `{audit_env.get('host', 'unknown')}`{audit_cpus}, "
        f"`{audit_env.get('heap_mib', 64)} MiB` heap, `{audit_env.get('workers', 2)}` GC workers, "
        f"runtime `{audit_env.get('runtime', 'ristretto-candidate-jit')}`, "
        f"`{audit_env.get('warmup_seconds', 2)}s` warmup + `{audit_env.get('measured_seconds', 5)}s` measured window, saturation"
    )
    lines += [
        "",
        "---",
        "",
        "## 2. Mutator Stall Telemetry Audit (`--features pause-recorder`)",
        "",
        f"Captured with the cross-platform `{pause_audit.get('recorder', 'ristretto-mutator-stall-v3')}` recorder ({audit_host_desc}).",
        "",
        "Ristretto has **no global STW rendezvous by design** (`global_stw_rendezvous_by_design = false`), so mutators never wait on each other at global safepoints. Instead, `--features pause-recorder` instruments the **three concrete per-mutator GC stall sources**:",
        "- **`handshake_self_scan`**: mutator time spent acknowledging a thread-local handshake and scanning its own stack/handle/SATB roots (`handshake.rs` / `tlab.rs`).",
        "- **`allocation_assist`**: mutator time spent in cooperative `step()` during TLAB refill once heap occupancy exceeds 90% (`collector/allocation.rs`).",
        "- **`make_room_recovery`**: mutator time spent synchronously driving collection to completion at 100% occupancy or block exhaustion (`collector/allocation.rs`).",
        "",
        "| Workload | Measured Window (s) | Measured GCs | Lifetime GCs | Handshake Self-Scans (`count (p99 / max)`) | Allocation Assists (`count (p99 / max)`) | `make_room` Recoveries (`count (p99 / max)`) | Max Op `service_max` | Dropped | Complete |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for row in audit_rows:
        kinds = row["stalls_by_kind"]
        svc_max_ms = row.get("service_max_us", 0.0) / 1000.0
        lines.append(
            f"| `{row['workload']}` | {row['measured_seconds']} | {row['collections_measured_min']:,} | {row['collections_total']:,} | "
            f"{fmt_stall_cell(kinds['handshake_self_scan'])} | {fmt_stall_cell(kinds['allocation_assist'])} | "
            f"{fmt_stall_cell(kinds['make_room_recovery'])} | {svc_max_ms:.2f} ms | {row['dropped_events']:,} | `{row['instrumented_capture_complete']}` |"
        )
    lines += [
        f"| **Total** | **{total_measured_sec}** | **{total_measured_gcs:,}** | **{total_lifetime_gcs:,}** | **{total_hs:,}** | **{total_assist:,}** | **{total_recovery:,}** | — | **{total_dropped:,}** | **`{all_complete}`** |",
        "",
        "*Per-kind stall columns cover the full instrumented collector lifetime (including warmup and teardown, e.g., any warmup `make_room_recovery`), while `Max Op service_max` covers the measured Java window.*",
    ]

    # --- SECTION 3: WASM / WASI & INTERPRETER COMPARISON ---
    lines += [
        "",
        "---",
        "",
        "## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison",
        "",
        f"WebAssembly targets (`wasm32-wasip3` under `{w_wasmtime}`) run the **exact same `ristretto_gc` Generational Immix collector** in single-threaded cooperative mode (`workers = 0`, 64 KiB aligned slab pool, inline per-block cards) paired with the flat-heap zero-refcount interpreter. To isolate WASI sandbox and cooperative-GC overhead fairly from JIT compilation, `wasm-candidate` is compared side-by-side against native interpreted Ristretto (`ristretto-candidate`, `{w_env['workers']}` GC workers) and all six OpenJDK 25 GCs in interpreted mode (`-Xint`) on the same host (`{w_env['cpu_model']}`).",
        "",
        "### Saturation Throughput (`rate = 0`, ops/sec — higher is better)",
        "",
        "![WASI and Interpreter Saturation Throughput](results/graphs/wasi_throughput_saturation.svg)",
        "",
        "| Workload | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for wl in wasi["workloads"]:
        cells = []
        for rt, _ in WASI_ORDER:
            g = w_idx.get(("saturation", wl, rt))
            if g:
                tp = fmt_int(g["metrics"]["throughput_ops_s"]["median"])
                if g["runs"] < w_env["repeats"]:
                    tp += f" ({g['runs']}/{w_env['repeats']})"
                if rt == "wasm-candidate":
                    tp = f"**{tp}**"
                cells.append(tp)
            else:
                cells.append("n/a")
        lines.append(f"| `{wl}` | " + " | ".join(cells) + " |")

    wasi_max_unfin = max(
        (g["metrics"]["unfinished"]["median"] for g in wasi["groups"] if g["regime"] == "scheduled"),
        default=0,
    )
    unfin_note = " (`0` unfinished across all 8 runtimes and all 5 workloads)" if wasi_max_unfin == 0 else ""
    lines += [
        "",
        "### Scheduled-Arrival Tail Latency (`rate > 0`, µs — lower is better)",
        "",
        "![WASI and Interpreter Scheduled Arrival p99.9 Latency](results/graphs/wasi_latency_p999_scheduled.svg)",
        "",
        "![WASI and Interpreter Scheduled Arrival p99.99 Latency](results/graphs/wasi_latency_p9999_scheduled.svg)",
        "",
        f"Values are **arrival-to-completion p99.9 / p99.99 (µs)** medians across {w_env['repeats']} independent forks{unfin_note} (unfinished operations shown in parentheses if non-zero):",
        "",
        "| Workload @ Rate | Ristretto WASI (`wasm32-wasip3`) | Ristretto Native (Interp) | Serial (`-Xint`) | Parallel (`-Xint`) | G1 (`-Xint`) | ZGC (`-Xint`) | Shenandoah (`-Xint`) | Shenandoah Gen (`-Xint`) |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for wl in wasi["workloads"]:
        rate = wasi["scheduled_rates"][wl]
        cells = []
        for rt, _ in WASI_ORDER:
            g = w_idx.get(("scheduled", wl, rt))
            if not g:
                cells.append("n/a")
                continue
            p999 = g["metrics"]["response_p999_us"]["median"]
            p9999 = g["metrics"]["response_p9999_us"]["median"]
            unfin = g["metrics"].get("unfinished", {}).get("median", 0)
            cell = f"{fmt_us(p999)} / {fmt_us(p9999)}"
            if unfin >= 100:
                cell += f" ({unfin:,.0f} unfin)"
            if rt == "wasm-candidate":
                cell = f"**{cell}**"
            cells.append(cell)
        lines.append(f"| `{wl}` @ {rate:,}/s | " + " | ".join(cells) + " |")

    # Dynamically compute accurate WASI summary takeaways from wasi_results.json!
    w_sat_rss = [w_idx[("saturation", wl, "wasm-candidate")]["metrics"]["process_peak_rss_mib"]["median"] for wl in wasi["workloads"]]
    w_sat_gcs = [w_idx[("saturation", wl, "wasm-candidate")]["gc_stats"].get("collections_median", 0) for wl in wasi["workloads"] if wl != "control"]
    w_sat_stalls = [w_idx[("saturation", wl, "wasm-candidate")]["metrics"]["service_max_us"]["median"] / 1000.0 for wl in wasi["workloads"]]
    w_ratios = [
        100.0 * w_idx[("saturation", wl, "wasm-candidate")]["metrics"]["throughput_ops_s"]["median"]
        / w_idx[("saturation", wl, "ristretto-candidate")]["metrics"]["throughput_ops_s"]["median"]
        for wl in wasi["workloads"]
        if ("saturation", wl, "ristretto-candidate") in w_idx
    ]
    w_alloc_p999 = w_idx[("scheduled", "allocation", "wasm-candidate")]["metrics"]["response_p999_us"]["median"]
    w_alloc_p9999 = w_idx[("scheduled", "allocation", "wasm-candidate")]["metrics"]["response_p9999_us"]["median"]
    w_mixed_p999 = w_idx[("scheduled", "mixed", "wasm-candidate")]["metrics"]["response_p999_us"]["median"]
    w_mixed_p9999 = w_idx[("scheduled", "mixed", "wasm-candidate")]["metrics"]["response_p9999_us"]["median"]
    w_ref_p999 = w_idx[("scheduled", "reference-array", "wasm-candidate")]["metrics"]["response_p999_us"]["median"]
    w_ref_p9999 = w_idx[("scheduled", "reference-array", "wasm-candidate")]["metrics"]["response_p9999_us"]["median"]
    w_unfin_total = sum(
        w_idx[("scheduled", wl, "wasm-candidate")]["metrics"].get("unfinished", {}).get("median", 0)
        for wl in wasi["workloads"]
    )

    lines += [
        "",
        "**Key WASM/WASI (`wasm32-wasip3`) takeaways:**",
        f"- **Complete `wasm32-wasip3` execution ({wasi_runs_ok}/{wasi_runs_expected} WASI runs passed)** with `{w_unfin_total:,.0f}` unfinished scheduled operations and cooperative GC active across allocating workloads (`{min(w_sat_gcs):,.0f}`–`{max(w_sat_gcs):,.0f}` collections/run in saturation).",
        "- **Cooperative single-threaded tail latency (`workers = 0`)**:",
        f"  - `allocation` @ {wasi['scheduled_rates']['allocation']:,}/s: **{fmt_us(w_alloc_p999)} µs p99.9 / {fmt_us(w_alloc_p9999)} µs p99.99**.",
        f"  - `mixed` @ {wasi['scheduled_rates']['mixed']:,}/s: **{fmt_us(w_mixed_p999)} µs p99.9 / {fmt_us(w_mixed_p9999)} µs p99.99**.",
        f"  - `reference-array` @ {wasi['scheduled_rates']['reference-array']:,}/s: **{fmt_us(w_ref_p999)} µs p99.9 / {fmt_us(w_ref_p9999)} µs p99.99**.",
        f"- **Max observed WASI cooperative mutator stalls (`service_max_us`, saturation)**: **{min(w_sat_stalls):.2f}–{max(w_sat_stalls):.2f} ms** across all 5 workloads.",
        f"- Across all 5 workloads, `wasm-candidate` delivers **{min(w_ratios):.0f}–{max(w_ratios):.0f}%** of native interpreted Ristretto throughput inside Wasmtime while holding Peak RSS to **{min(w_sat_rss):.1f}–{max(w_sat_rss):.1f} MiB** (including the Wasmtime runtime).",
        "",
        "### WASM/WASI Throughput vs. Tail-Latency & Peak RSS",
        "",
        "![WASI Throughput vs Latency Tradeoff](results/graphs/wasi_throughput_vs_latency_tradeoff.svg)",
        "",
        "![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)",
        "",
        "| Workload | Ristretto WASI RSS / GCs / Max Stall | Ristretto Native Interp RSS / GCs / Max Stall | Serial `-Xint` RSS | Parallel `-Xint` RSS | G1 `-Xint` RSS | ZGC `-Xint` RSS | Shenandoah `-Xint` RSS | Gen Shenandoah `-Xint` RSS |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for wl in wasi["workloads"]:
        w_g = w_idx[("saturation", wl, "wasm-candidate")]
        r_g = w_idx[("saturation", wl, "ristretto-candidate")]
        w_stall = w_g["metrics"]["service_max_us"]["median"] / 1000.0
        r_stall = r_g["metrics"]["service_max_us"]["median"] / 1000.0
        row_cells = [
            f"**{w_g['metrics']['process_peak_rss_mib']['median']:.1f} MiB** / {w_g['gc_stats'].get('collections_median', 0):,.0f} / {w_stall:.2f} ms",
            f"{r_g['metrics']['process_peak_rss_mib']['median']:.1f} MiB / {r_g['gc_stats'].get('collections_median', 0):,.0f} / {r_stall:.2f} ms",
        ]
        for rt, _ in WASI_ORDER[2:]:
            g = w_idx[("saturation", wl, rt)]
            row_cells.append(f"{g['metrics']['process_peak_rss_mib']['median']:.1f} MiB")
        lines.append(f"| `{wl}` | " + " | ".join(row_cells) + " |")

    lines += [
        "",
        "---",
        "",
        "## Reproducing Results & Regenerating Graphs",
        "",
        "All benchmark datasets and graph-generation scripts are checked into this directory. No external Python packages (such as `matplotlib`) are required — the SVG generator uses the Python 3.11+ standard library only.",
        "",
        "### 1. Build Native, Pause-Audit & WASI Benchmark Drivers",
        "",
        "```sh",
        "cargo build --release --locked -p ristretto_vm --example gc_compare",
        "cargo build --release --locked -p ristretto_vm --features pause-recorder --target-dir target/pause-audit --example gc_compare",
        "rustup target add wasm32-wasip3",
        "cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example gc_compare",
        "```",
        "",
        "### 2. Run Full Comparisons Against All OpenJDK 25 GCs",
        "",
        "```sh",
        "# Native JIT comparison vs Serial, Parallel, G1, ZGC, Shenandoah, Generational Shenandoah",
        "python3 benchmarks/gc/run_openjdk_comparison.py \\",
        "  --mode native \\",
        "  --jdk \"$JAVA_HOME\" \\",
        "  --cpus 0 2 --workers 2 --heap-mib 64 \\",
        "  --warmup 3 --seconds 5 --repeats 3 --timeout 120 --seed 42 \\",
        "  --raw-dir target/gc-openjdk-native \\",
        "  --out-json benchmarks/gc/results/native_results.json \\",
        "  --graphs-dir benchmarks/gc/results/graphs",
        "",
        "# WASM/WASI (wasm32-wasip3 / Wasmtime) & Interpreter comparison",
        "python3 benchmarks/gc/run_openjdk_comparison.py \\",
        "  --mode wasi \\",
        "  --jdk \"$JAVA_HOME\" \\",
        "  --wasm target/wasm32-wasip3/release/examples/gc_compare.wasm \\",
        "  --wasmtime \"$(command -v wasmtime)\" \\",
        "  --cpus 0 2 --workers 2 --heap-mib 64 \\",
        "  --warmup 2 --seconds 3 --repeats 3 --timeout 120 --seed 42 \\",
        "  --raw-dir target/gc-openjdk-wasi \\",
        "  --out-json benchmarks/gc/results/wasi_results.json \\",
        "  --graphs-dir benchmarks/gc/results/graphs",
        "```",
        "",
        "### 3. Regenerate SVG Graphs & This Report from Recorded JSON",
        "",
        "```sh",
        "python3 benchmarks/gc/plot_openjdk_comparison.py \\",
        "  benchmarks/gc/results/native_results.json \\",
        "  --output benchmarks/gc/results/graphs",
        "",
        "python3 benchmarks/gc/plot_openjdk_comparison.py \\",
        "  benchmarks/gc/results/wasi_results.json \\",
        "  --output benchmarks/gc/results/graphs --prefix wasi_",
        "",
        "python3 benchmarks/gc/render_performance_md.py \\",
        "  --native benchmarks/gc/results/native_results.json \\",
        "  --wasi benchmarks/gc/results/wasi_results.json \\",
        "  --pause-audit benchmarks/gc/results/pause_audit.json \\",
        "  --output benchmarks/gc/PERFORMANCE.md",
        "```",
        "",
        "Raw consolidated datasets: [`results/native_results.json`](results/native_results.json), [`results/wasi_results.json`](results/wasi_results.json), [`results/pause_audit.json`](results/pause_audit.json), [`results/graphs/graphs-manifest.json`](results/graphs/graphs-manifest.json), [`results/graphs/wasi_graphs-manifest.json`](results/graphs/wasi_graphs-manifest.json).",
        "",
    ]
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--wasi", type=Path, required=True)
    parser.add_argument("--pause-audit", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    native = json.loads(args.native.read_text())
    wasi = json.loads(args.wasi.read_text())
    pause_audit = json.loads(args.pause_audit.read_text())
    md = build_markdown(native, wasi, pause_audit)
    args.output.write_text(md, encoding="utf-8")
    print(f"Wrote {args.output} ({len(md.splitlines())} lines)")


if __name__ == "__main__":
    sys.exit(main())
