#!/usr/bin/env python3
"""Render benchmarks/standard/PERFORMANCE.md directly from recorded JSON datasets."""
from __future__ import annotations

import argparse
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent


def idx(data: dict) -> dict[tuple[str, str], dict]:
    return {(g["benchmark"], g["runtime"]): g for g in data["groups"]}


def fmt_ms(us: float | None) -> str:
    if us is None:
        return "—"
    ms = us / 1000.0
    if ms >= 1000.0:
        return f"{ms:,.1f}"
    if ms >= 10.0:
        return f"{ms:,.2f}"
    return f"{ms:,.3f}"


def fmt_pct(v: float | None) -> str:
    if v is None:
        return "—"
    if v < 1.0:
        return f"{v:.2f}%"
    return f"{v:.1f}%"


def fmt_x(v: float | None) -> str:
    if v is None:
        return "—"
    return f"{v:.2f}×"


def fmt_mib(v: float | None) -> str:
    if v is None:
        return "—"
    return f"{v:.1f} MiB"


def status_badge(pct: float | None) -> str:
    if pct is None:
        return "n/a"
    if pct >= 50.0:
        return "PASS (≥50%)"
    if pct >= 35.0:
        return "FLOOR (35–50%)"
    return "GAP (<35%)"


def build_markdown(
    native: dict,
    wasi: dict | None,
    profile: dict | None,
    startup: dict | None = None,
) -> str:
    n_env = native["environment"]
    n_idx = idx(native)
    n_sum = native["summary_by_runtime"]
    n_bm = native["benchmarks"]
    n_int = native["integrity"]
    n_man = native["build_manifest"]

    w_env = wasi["environment"] if wasi else {}
    w_idx = idx(wasi) if wasi else {}
    w_sum = wasi["summary_by_runtime"] if wasi else {}
    w_bm = {b["name"]: b for b in wasi["benchmarks"]} if wasi else {}
    w_int = wasi["integrity"] if wasi else {}

    r_sum = n_sum.get("ristretto-jit", {})
    c1_sum = n_sum.get("openjdk-c1", {})
    overall_gm = r_sum.get("overall_geomean_pct")
    min_pct = r_sum.get("min_benchmark_pct")
    max_pct = r_sum.get("max_benchmark_pct")
    at_50 = r_sum.get("benchmarks_at_or_above_50pct", 0)
    at_35 = r_sum.get("benchmarks_at_or_above_35pct", 0)
    total_b = r_sum.get("benchmarks_measured", len(n_bm))

    java_lines = (n_env.get("java") or "").splitlines()
    java_ver = java_lines[0] if java_lines else "OpenJDK 25"
    java_rt = f" ({java_lines[1]})" if len(java_lines) > 1 else ""

    lines: list[str] = [
        "# Ristretto Standard Performance Benchmarks (AWFY + SciMark 2.0)",
        "",
        "Measured end-to-end execution performance on **19 unmodified standard JVM benchmarks** — "
        "**Are We Fast Yet (AWFY, 14 benchmarks)** and **NIST SciMark 2.0 (5 numeric kernels)** — "
        "comparing **Ristretto** (Native Cranelift Fast-Path JIT, Native Interpreted, and WebAssembly "
        "`wasm32-wasip3` / Wasmtime) against **OpenJDK 25 HotSpot** (default tiered C2 + G1, C1 Tier-1 "
        "`-XX:TieredStopAtLevel=1`, and interpreted `-Xint`).",
        "",
        "All charts below are deterministic vector SVGs generated directly from the recorded JSON datasets "
        "using the zero-dependency Python stdlib script [`plot_openjdk_comparison.py`](plot_openjdk_comparison.py).",
        "",
        "### Target Scorecard (Baseline vs. ≥50% of OpenJDK 25 C2 Goal)",
        "",
        "| Criterion | Target | Ristretto Immix JIT (Current) | OpenJDK 25 C1 (Ref) | Status |",
        "|---|---:|---:|---:|---|",
        f"| **Overall Geomean (19 benchmarks)** | **≥ 50.0%** | **{fmt_pct(overall_gm)}** | {fmt_pct(c1_sum.get('overall_geomean_pct'))} | {status_badge(overall_gm)} |",
        f"| **AWFY Micro Geomean (9)** | ≥ 50.0% | **{fmt_pct(r_sum.get('category_geomean_pct', {}).get('awfy-micro'))}** | {fmt_pct(c1_sum.get('category_geomean_pct', {}).get('awfy-micro'))} | {status_badge(r_sum.get('category_geomean_pct', {}).get('awfy-micro'))} |",
        f"| **AWFY Macro Geomean (5)** | ≥ 50.0% | **{fmt_pct(r_sum.get('category_geomean_pct', {}).get('awfy-macro'))}** | {fmt_pct(c1_sum.get('category_geomean_pct', {}).get('awfy-macro'))} | {status_badge(r_sum.get('category_geomean_pct', {}).get('awfy-macro'))} |",
        f"| **SciMark 2.0 Geomean (5)** | ≥ 50.0% | **{fmt_pct(r_sum.get('category_geomean_pct', {}).get('scimark2'))}** | {fmt_pct(c1_sum.get('category_geomean_pct', {}).get('scimark2'))} | {status_badge(r_sum.get('category_geomean_pct', {}).get('scimark2'))} |",
        f"| **Lowest Single Benchmark (Floor)** | **≥ 35.0%** | **{fmt_pct(min_pct)}** (best: {fmt_pct(max_pct)}) | {fmt_pct(c1_sum.get('min_benchmark_pct'))} | {'PASS' if (min_pct is not None and min_pct >= 35.0) else 'GAP'} |",
        f"| **Benchmarks ≥ 50% / ≥ 35%** | 19 / 19 | **{at_50} / {total_b}** (≥50%), **{at_35} / {total_b}** (≥35%) | {c1_sum.get('benchmarks_at_or_above_50pct', 0)} / {total_b} | — |",
        "",
        "---",
        "",
        "## Test Environment & Methodology",
        "",
        "| Parameter | Native JIT Comparison | WASM/WASI & Interpreter Comparison |",
        "|---|---|---|",
        f"| **CPU** | {n_env.get('cpu')} ({n_env.get('logical_cpus')} logical CPUs) | {w_env.get('cpu', n_env.get('cpu'))} |",
        f"| **Memory** | {n_env.get('memory_gib')} GiB RAM | {w_env.get('memory_gib', n_env.get('memory_gib'))} GiB RAM |",
        f"| **OS / Platform** | `{n_env.get('platform')}` | `{w_env.get('platform', n_env.get('platform'))}` |",
        f"| **Rust Toolchain** | `{n_env.get('rustc')}` | `{w_env.get('rustc', n_env.get('rustc'))}` |",
        f"| **OpenJDK** | `{java_ver}`{java_rt} | `{java_ver}` |",
        f"| **Wasmtime** | — | `{w_env.get('wasmtime', '—')}` (`wasm32-wasip3`) |",
        f"| **Managed Heap Limit** | `{n_env.get('heap_mib')} MiB` (`-Xms{n_env.get('heap_mib')}m -Xmx{n_env.get('heap_mib')}m`) | `{w_env.get('heap_mib', n_env.get('heap_mib'))} MiB` |",
        f"| **GC Worker Threads** | `{n_env.get('workers')}` (Ristretto native) / HotSpot G1 default | `0` (WASI cooperative) / `{w_env.get('workers', n_env.get('workers'))}` (Native Interp) / HotSpot `-Xint` |",
        f"| **Measurement Window** | `{n_env.get('warmup_iters')}` warmup + `{n_env.get('measured_iters')}` measured iters × `{n_env.get('repeats')}` forks (median) | `{w_env.get('warmup_iters', '—')}` warmup + `{w_env.get('measured_iters', '—')}` measured iters × `{w_env.get('repeats', '—')}` forks (median) |",
        f"| **Run Integrity** | `{n_int.get('passed_runs')}/{n_int.get('total_runs')}` passed, `inputs_unchanged={n_int.get('inputs_unchanged')}` | `{w_int.get('passed_runs', '—')}/{w_int.get('total_runs', '—')}` passed, `inputs_unchanged={w_int.get('inputs_unchanged', '—')}` |",
        f"| **Bytecode SHA-256** | `{str(n_man.get('classes_sha256', ''))[:16]}…` ({n_man.get('class_count')} Java 8 classes) | Identical bytecode (`{str(n_man.get('classes_sha256', ''))[:16]}…`) |",
        "",
        "### Pinned Upstream Benchmark Sources",
        "",
        f"- **Are We Fast Yet (AWFY, MIT)**: `smarr/are-we-fast-yet` commit `{n_man.get('awfy_commit')}` (archive SHA-256 `{str(n_man.get('awfy_sha256', ''))[:16]}…`)",
        f"- **NIST SciMark 2.0 (Public Domain)**: `https://math.nist.gov/scimark2/scimark2src.zip` (archive SHA-256 `{str(n_man.get('scimark2_sha256', ''))[:16]}…`)",
        "- All benchmark algorithms execute **unmodified**; [`StandardBenchDriver.java`](StandardBenchDriver.java) runs fixed inner work units per iteration, verifies every benchmark's result checksum/residual, and emits per-iteration timing.",
        "",
        "### Workloads",
        "",
        "| Benchmark | Category | Description | Native JIT `inner` | WASI / Interp `inner` |",
        "|---|---|---|---:|---:|",
    ]
    for b in n_bm:
        w_inner = w_bm.get(b["name"], {}).get("inner", "—")
        lines.append(
            f"| `{b['name']}` | `{b['category']}` | {b['description']} | `{b['inner']:,}` | "
            + (f"`{w_inner:,}`" if isinstance(w_inner, int) else str(w_inner))
            + " |"
        )

    lines += [
        "",
        "---",
        "",
        "## 1. Native JIT Comparison: Ristretto Immix JIT vs. OpenJDK 25 C2 & C1",
        "",
        "### Normalized Steady-State Performance (% of OpenJDK 25 C2 — higher is better)",
        "",
        "![Normalized Performance vs OpenJDK 25 C2](results/graphs/normalized_vs_c2.svg)",
        "",
        "![Category Geomean Breakdown](results/graphs/category_geomean.svg)",
        "",
        "| Benchmark | Category | Ristretto JIT (ms) | OpenJDK C2 (ms) | OpenJDK C1 (ms) | Ristretto vs C2 | Slowdown vs C2 | Ristretto vs C1 | Status |",
        "|---|---|---:|---:|---:|---:|---:|---:|---|",
    ]
    for b in n_bm:
        name = b["name"]
        rj = n_idx.get((name, "ristretto-jit"))
        c2 = n_idx.get((name, "openjdk-c2"))
        c1 = n_idx.get((name, "openjdk-c1"))
        pct_c2 = rj.get("pct_of_baseline") if rj else None
        slow_c2 = rj.get("slowdown_vs_baseline") if rj else None
        pct_c1 = (
            100.0 * float(c1["steady_median_us"]) / float(rj["steady_median_us"])
            if (rj and c1 and rj.get("steady_median_us"))
            else None
        )
        lines.append(
            f"| `{name}` | `{b['category']}` | **{fmt_ms(rj['steady_median_us'] if rj else None)}** | "
            f"{fmt_ms(c2['steady_median_us'] if c2 else None)} | {fmt_ms(c1['steady_median_us'] if c1 else None)} | "
            f"**{fmt_pct(pct_c2)}** | {fmt_x(slow_c2)} | {fmt_pct(pct_c1)} | {status_badge(pct_c2)} |"
        )

    lines.append(
        f"| **Overall Geomean** | **All 19** | — | — | — | **{fmt_pct(overall_gm)}** | "
        f"{fmt_x(100.0 / overall_gm if overall_gm else None)} | "
        f"{fmt_pct(100.0 * overall_gm / c1_sum['overall_geomean_pct'] if (overall_gm and c1_sum.get('overall_geomean_pct')) else None)} | "
        f"**{status_badge(overall_gm)}** |"
    )

    # SciMark 2.0 MFLOPS table.
    sci_bms = [b for b in n_bm if b["suite"] == "scimark2"]
    if sci_bms:
        lines += [
            "",
            "### SciMark 2.0 Throughput (MFLOPS — higher is better)",
            "",
            "| Kernel | Ristretto JIT (MFLOPS) | OpenJDK C2 (MFLOPS) | OpenJDK C1 (MFLOPS) | Ristretto vs C2 |",
            "|---|---:|---:|---:|---:|",
        ]
        for b in sci_bms:
            name = b["name"]
            rj = n_idx.get((name, "ristretto-jit"))
            c2 = n_idx.get((name, "openjdk-c2"))
            c1 = n_idx.get((name, "openjdk-c1"))
            r_mf = f"{rj['mflops_median']:,.1f}" if (rj and rj.get("mflops_median") is not None) else "—"
            c2_mf = f"{c2['mflops_median']:,.1f}" if (c2 and c2.get("mflops_median") is not None) else "—"
            c1_mf = f"{c1['mflops_median']:,.1f}" if (c1 and c1.get("mflops_median") is not None) else "—"
            lines.append(
                f"| `{name}` | **{r_mf}** | {c2_mf} | {c1_mf} | **{fmt_pct(rj.get('pct_of_baseline') if rj else None)}** |"
            )

    # Warmup curves section.
    lines += [
        "",
        "### Warmup Behavior & Time-to-Steady-State",
        "",
        "![Warmup Curves](results/graphs/warmup_curves.svg)",
        "",
        "| Benchmark | Ristretto Iter-1 (ms) | OpenJDK C2 Iter-1 (ms) | Ristretto Steady Iter | OpenJDK C2 Steady Iter | Ristretto Steady CV | OpenJDK C2 Steady CV |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for b in n_bm:
        name = b["name"]
        rj = n_idx.get((name, "ristretto-jit"))
        c2 = n_idx.get((name, "openjdk-c2"))
        r_cv = f"{rj['steady_cv'] * 100:.1f}%" if rj else "—"
        c2_cv = f"{c2['steady_cv'] * 100:.1f}%" if c2 else "—"
        lines.append(
            f"| `{name}` | {fmt_ms(rj['first_iter_us'] if rj else None)} | "
            f"{fmt_ms(c2['first_iter_us'] if c2 else None)} | "
            f"{rj['warmup_steady_iter'] if rj else '—'} | {c2['warmup_steady_iter'] if c2 else '—'} | "
            f"{r_cv} | {c2_cv} |"
        )

    # Peak RSS section.
    lines += [
        "",
        "### Whole-Process Peak RSS Memory (Native JIT)",
        "",
        "![Native Peak RSS Memory](results/graphs/memory_peak_rss.svg)",
        "",
        "| Benchmark | Ristretto JIT RSS / GCs | OpenJDK C2 RSS | OpenJDK C1 RSS | Ristretto / C2 RSS |",
        "|---|---:|---:|---:|---:|",
    ]
    for b in n_bm:
        name = b["name"]
        rj = n_idx.get((name, "ristretto-jit"))
        c2 = n_idx.get((name, "openjdk-c2"))
        c1 = n_idx.get((name, "openjdk-c1"))
        r_rss = rj.get("peak_rss_mib") if rj else None
        c2_rss = c2.get("peak_rss_mib") if c2 else None
        c1_rss = c1.get("peak_rss_mib") if c1 else None
        gcs = rj.get("gc_collections") if rj else None
        ratio = (r_rss / c2_rss) if (r_rss and c2_rss) else None
        lines.append(
            f"| `{name}` | **{fmt_mib(r_rss)}** / {gcs if gcs is not None else '—'} | "
            f"{fmt_mib(c2_rss)} | {fmt_mib(c1_rss)} | {fmt_x(ratio)} |"
        )
    lines.append(
        f"| **Suite Median** | **{fmt_mib(r_sum.get('median_peak_rss_mib'))}** | "
        f"{fmt_mib(n_sum.get('openjdk-c2', {}).get('median_peak_rss_mib'))} | "
        f"{fmt_mib(c1_sum.get('median_peak_rss_mib'))} | "
        f"{fmt_x(r_sum['median_peak_rss_mib'] / n_sum['openjdk-c2']['median_peak_rss_mib'] if (r_sum.get('median_peak_rss_mib') and n_sum.get('openjdk-c2', {}).get('median_peak_rss_mib')) else None)} |"
    )

    # Section 2: Execution Profile Audit.
    if profile and profile.get("benchmarks"):
        lines += [
            "",
            "---",
            "",
            "## 2. JIT Execution Profile Telemetry Audit (`--features execution-profile`)",
            "",
            "Diagnostic capture of method compilation coverage, JIT compile time, generated machine code size, "
            "compiled vs. interpreted entries, and JIT rejection reasons per benchmark (separate instrumented build; "
            "never substituted for timing measurements).",
            "",
            "| Benchmark | Compiled Methods | Compile Time (ms) | Code Size (KiB) | Compiled Entries | Intrinsic Entries | Interp Entries | Rejected w/ Interp Entries |",
            "|---|---:|---:|---:|---:|---:|---:|---:|",
        ]
        for bp in profile["benchmarks"]:
            rej_cnt = len(bp.get("top_rejected_methods", []))
            lines.append(
                f"| `{bp['benchmark']}` | {bp['compiled_methods']} / {bp['total_methods_seen']} | "
                f"{bp['total_compile_ms']:.1f} | {bp['total_code_bytes'] / 1024.0:.1f} | "
                f"{bp['total_compiled_entries']:,} | {bp['total_intrinsic_entries']:,} | "
                f"{bp['total_interp_entries']:,} | {rej_cnt} |"
            )

    # Section 3: WASI & Interpreter Comparison.
    if wasi:
        wr_sum = w_sum.get("ristretto-wasi", {})
        wi_sum = w_sum.get("ristretto-int", {})
        lines += [
            "",
            "---",
            "",
            "## 3. WASM/WASI (`wasm32-wasip3` / Wasmtime) & Interpreter-Tier Comparison",
            "",
            "Comparing Ristretto compiled to `wasm32-wasip3` (single-threaded cooperative GC, `workers = 0`) "
            "and Ristretto Native Interpreted (`-Xint` equivalent) against OpenJDK 25 `-Xint` on identical bytecode "
            "and scaled inner work counts.",
            "",
            "![WASI and Interpreter Normalized vs OpenJDK -Xint](results/graphs/wasi_normalized_vs_xint.svg)",
            "",
            "![WASI and Interpreter Category Geomean](results/graphs/wasi_category_geomean.svg)",
            "",
            "| Benchmark | Category | Ristretto WASI (ms) | Ristretto Native Interp (ms) | OpenJDK `-Xint` (ms) | WASI vs Native Interp | Native Interp vs `-Xint` | WASI vs `-Xint` |",
            "|---|---|---:|---:|---:|---:|---:|---:|",
        ]
        for b in wasi["benchmarks"]:
            name = b["name"]
            rw = w_idx.get((name, "ristretto-wasi"))
            ri = w_idx.get((name, "ristretto-int"))
            oi = w_idx.get((name, "openjdk-int"))
            w_vs_i = (
                100.0 * float(ri["steady_median_us"]) / float(rw["steady_median_us"])
                if (rw and ri and rw.get("steady_median_us"))
                else None
            )
            lines.append(
                f"| `{name}` | `{b['category']}` | **{fmt_ms(rw['steady_median_us'] if rw else None)}** | "
                f"{fmt_ms(ri['steady_median_us'] if ri else None)} | {fmt_ms(oi['steady_median_us'] if oi else None)} | "
                f"{fmt_pct(w_vs_i)} | {fmt_pct(ri.get('pct_of_baseline') if ri else None)} | "
                f"**{fmt_pct(rw.get('pct_of_baseline') if rw else None)}** |"
            )
        wasi_vs_interp_gm = (
            100.0 * wr_sum["overall_geomean_pct"] / wi_sum["overall_geomean_pct"]
            if (wr_sum.get("overall_geomean_pct") and wi_sum.get("overall_geomean_pct"))
            else None
        )
        lines.append(
            f"| **Overall Geomean** | **All {len(wasi['benchmarks'])}** | — | — | — | "
            f"**{fmt_pct(wasi_vs_interp_gm)}** | **{fmt_pct(wi_sum.get('overall_geomean_pct'))}** | "
            f"**{fmt_pct(wr_sum.get('overall_geomean_pct'))}** |"
        )

        lines += [
            "",
            "### Whole-Process Peak RSS Memory (WASI & Interpreter)",
            "",
            "![WASI Peak RSS Memory](results/graphs/wasi_memory_peak_rss.svg)",
            "",
            "| Runtime | Median Peak RSS (MiB) |",
            "|---|---:|",
            f"| **Ristretto WASI (`wasm32-wasip3`)** | **{fmt_mib(wr_sum.get('median_peak_rss_mib'))}** |",
            f"| **Ristretto Native (Interp)** | **{fmt_mib(wi_sum.get('median_peak_rss_mib'))}** |",
            f"| **OpenJDK 25 (`-Xint`)** | {fmt_mib(w_sum.get('openjdk-int', {}).get('median_peak_rss_mib'))} |",
        ]

    # Section 4: Cold Startup & First-Iteration Latency (kept separate from compute geomean).
    if startup and startup.get("groups"):
        s_groups = startup["groups"]
        s_benches = startup.get("benchmarks") or [
            {"name": name, "description": ""} for name in s_groups
        ]
        s_repeats = startup.get("repeats", "?")
        s_os = startup.get("os", "")
        has_wasi_startup = any(
            "ristretto-wasi" in s_groups.get(b["name"], {}) or "ristretto-wasi-aot" in s_groups.get(b["name"], {})
            for b in s_benches
        )
        lines += [
            "",
            "---",
            "",
            "## 4. Cold Startup & First-Iteration Latency",
            "",
            f"Median wall-clock latency across `{s_repeats}` cold process launches per runtime"
            + (f" (`{s_os}`)" if s_os else "")
            + " comparing Ristretto (JIT, JIT + CDS, Interp + CDS, WASI, WASI AOT + CDS) against OpenJDK 25 "
            "(C2 default, C1 Tier-1, `-Xint`). Cold startup is measured orthogonally and is **excluded** from the "
            "19-benchmark steady-state compute geometric mean above.",
            "",
            "![Cold Startup Comparison](results/graphs/startup_comparison.svg)",
            "",
        ]
        if has_wasi_startup:
            lines += [
                "| Benchmark | Description | Ristretto JIT + CDS (ms) | Ristretto JIT (ms) | OpenJDK C2 (ms) | JIT + CDS / C2 | Ristretto WASI AOT + CDS (ms) | Ristretto WASI (ms) |",
                "|---|---|---:|---:|---:|---:|---:|---:|",
            ]
        else:
            lines += [
                "| Benchmark | Description | Ristretto JIT + CDS (ms) | Ristretto JIT (ms) | OpenJDK C2 (ms) | JIT + CDS / C2 |",
                "|---|---|---:|---:|---:|---:|",
            ]
        for b in s_benches:
            name = b["name"]
            desc = b.get("description", "")
            g = s_groups.get(name, {})
            r_cds = g.get("ristretto-jit-cds", {}).get("median_ms")
            r_jit = g.get("ristretto-jit", {}).get("median_ms")
            o_c2 = g.get("openjdk-c2", {}).get("median_ms")
            ratio = (float(r_cds) / float(o_c2)) if (r_cds and o_c2) else None
            ratio_str = f"{ratio:.2f}×" if ratio is not None else "—"
            r_cds_s = f"**{float(r_cds):.2f}**" if r_cds is not None else "—"
            r_jit_s = f"{float(r_jit):.2f}" if r_jit is not None else "—"
            o_c2_s = f"{float(o_c2):.2f}" if o_c2 is not None else "—"
            if has_wasi_startup:
                r_waot = g.get("ristretto-wasi-aot", {}).get("median_ms")
                r_wasi = g.get("ristretto-wasi", {}).get("median_ms")
                r_waot_s = f"{float(r_waot):.2f}" if r_waot is not None else "—"
                r_wasi_s = f"{float(r_wasi):.2f}" if r_wasi is not None else "—"
                lines.append(
                    f"| `{name}` | {desc} | {r_cds_s} | {r_jit_s} | {o_c2_s} | {ratio_str} | {r_waot_s} | {r_wasi_s} |"
                )
            else:
                lines.append(
                    f"| `{name}` | {desc} | {r_cds_s} | {r_jit_s} | {o_c2_s} | {ratio_str} |"
                )

    lines += [
        "",
        "---",
        "",
        "## Reproducing Results & Regenerating Graphs",
        "",
        "All harness, plotting, and report scripts use Python 3.11+ standard library only (cross-platform: Windows, Linux, macOS). "
        "Upstream AWFY and SciMark 2.0 sources are automatically downloaded and SHA-256 verified on first run.",
        "",
        "### 1. Build Native, Execution-Profile & WASI Drivers",
        "",
        "```sh",
        "cargo build --release --locked -p ristretto_vm --example standard_bench",
        "cargo build --release --locked -p ristretto_vm --features execution-profile --target-dir target/exec-profile --example standard_bench",
        "rustup target add wasm32-wasip3",
        "cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example standard_bench",
        "```",
        "",
        "### 2. Run Comparisons & Telemetry Profile",
        "",
        "```sh",
        "# Native JIT comparison vs OpenJDK 25 C2 (default) & C1",
        "python3 benchmarks/standard/run_openjdk_comparison.py \\",
        "  --mode native --jdk \"$JAVA_HOME\" \\",
        f"  --heap-mib {n_env.get('heap_mib', 256)} --workers {n_env.get('workers', 2)} --warmup {n_env.get('warmup_iters', 6)} --measured {n_env.get('measured_iters', 6)} --repeats {n_env.get('repeats', 3)} --seed {n_env.get('seed', 42)} \\",
        "  --out-json benchmarks/standard/results/native_results.json \\",
        "  --graphs-dir benchmarks/standard/results/graphs",
        "",
        "# WASM/WASI (wasm32-wasip3 / Wasmtime) & Native Interpreter vs OpenJDK 25 -Xint",
        "# (On Windows hosts, also pass --wasm-jdk /path/to/linux-jdk-25 for POSIX WASI guest modules)",
        "python3 benchmarks/standard/run_openjdk_comparison.py \\",
        "  --mode wasi --jdk \"$JAVA_HOME\" --wasmtime \"$(command -v wasmtime)\" \\",
        f"  --heap-mib {w_env.get('heap_mib', 256)} --workers {w_env.get('workers', 2)} --warmup {w_env.get('warmup_iters', 1)} --measured {w_env.get('measured_iters', 2)} --repeats {w_env.get('repeats', 3)} --seed {w_env.get('seed', 42)} \\",
        "  --out-json benchmarks/standard/results/wasi_results.json \\",
        "  --graphs-dir benchmarks/standard/results/graphs",
        "",
        "# Diagnostic JIT execution profile",
        "python3 benchmarks/standard/run_openjdk_comparison.py \\",
        "  --mode profile --jdk \"$JAVA_HOME\" \\",
        f"  --heap-mib {n_env.get('heap_mib', 256)} --workers {n_env.get('workers', 2)} --warmup 2 --measured 2 \\",
        "  --out-json benchmarks/standard/results/execution_profile.json",
        "",
        "# Cold Startup & First-Iteration Latency (+ CDS / WASI AOT)",
        "python3 benchmarks/standard/run_startup_benchmarks.py \\",
        "  --jdk \"$JAVA_HOME\" --wasmtime \"$(command -v wasmtime)\" --repeats 5 \\",
        "  --out-json benchmarks/standard/results/startup_results.json \\",
        "  --out-svg benchmarks/standard/results/graphs/startup_comparison.svg",
        "```",
        "",
        "### 3. Regenerate SVG Graphs & This Report from Recorded JSON",
        "",
        "```sh",
        "python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/native_results.json --output benchmarks/standard/results/graphs",
        "python3 benchmarks/standard/plot_openjdk_comparison.py benchmarks/standard/results/wasi_results.json --output benchmarks/standard/results/graphs --prefix wasi_",
        "python3 benchmarks/standard/render_performance_md.py \\",
        "  --native benchmarks/standard/results/native_results.json \\",
        "  --wasi benchmarks/standard/results/wasi_results.json \\",
        "  --profile benchmarks/standard/results/execution_profile.json \\",
        "  --startup benchmarks/standard/results/startup_results.json \\",
        "  --output benchmarks/standard/PERFORMANCE.md",
        "```",
        "",
    ]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description="Render benchmarks/standard/PERFORMANCE.md")
    parser.add_argument("--native", type=Path, required=True)
    parser.add_argument("--wasi", type=Path, default=None)
    parser.add_argument("--profile", type=Path, default=None)
    parser.add_argument("--startup", type=Path, default=None)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()

    native = json.loads(args.native.read_text(encoding="utf-8"))
    wasi = json.loads(args.wasi.read_text(encoding="utf-8")) if args.wasi and args.wasi.is_file() else None
    profile = json.loads(args.profile.read_text(encoding="utf-8")) if args.profile and args.profile.is_file() else None
    startup = json.loads(args.startup.read_text(encoding="utf-8")) if args.startup and args.startup.is_file() else None

    md = build_markdown(native, wasi, profile, startup=startup)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(md, encoding="utf-8")
    print(f"Rendered {args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
