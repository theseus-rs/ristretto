#!/usr/bin/env python3
"""Render Markdown performance reports from recorded DaCapo, Renaissance, and JMH JSON datasets.

Keeps each suite's geometric mean independent (never pooling DaCapo, Renaissance, JMH,
or AWFY + SciMark 2.0 into a single unweighted overall geomean).
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from plot_app_suites import JMH_CATEGORY_LABELS, JMH_CATEGORY_ORDER, SUITE_TITLES  # noqa: E402


def _fmt_ms(val: float | None) -> str:
    if val is None:
        return "—"
    if val >= 1000.0:
        return f"{val:,.1f}"
    if val >= 10.0:
        return f"{val:,.2f}"
    return f"{val:,.3f}"


def _fmt_pct(val: float | None) -> str:
    if val is None:
        return "—"
    return f"{val:.1f}%" if val >= 1.0 else f"{val:.2f}%"


def _fmt_x(val: float | None) -> str:
    if val is None:
        return "—"
    return f"{val:.2f}×"


def _fmt_mib(val: float | None) -> str:
    if val is None:
        return "—"
    return f"{val:.1f} MiB"


def _render_app_suite_section(data: dict, graphs_rel: str) -> list[str]:
    suite = str(data.get("suite", "app"))
    suite_title = SUITE_TITLES.get(suite, suite.title())
    version = str(data.get("version", ""))
    java_ver = str(data.get("java_version", "25"))
    env = data.get("environment") or {}
    groups = data.get("groups") or []
    by_key = {(g["workload"], g["runtime"]): g for g in groups}
    runtimes = list(data.get("runtimes") or ["ristretto-jit", "openjdk-c2"])
    has_c1 = "openjdk-c1" in runtimes
    workloads = list(data.get("workloads") or list(dict.fromkeys(g["workload"] for g in groups)))
    summary = data.get("summary_by_runtime") or {}
    r_sum = summary.get("ristretto-jit", {})
    c1_sum = summary.get("openjdk-c1", {})
    c2_sum = summary.get("openjdk-c2", {})

    meta_parts = [f"Java `{java_ver}`", f"Heap `{data.get('heap_mib', env.get('heap_mib', '?'))} MiB`"]
    if data.get("size"):
        meta_parts.append(f"Size `{data['size']}`")
    if data.get("iterations") is not None:
        meta_parts.append(f"Iterations `{data['iterations']}`")
    elif data.get("repetitions") is not None:
        meta_parts.append(f"Repetitions `{data['repetitions']}`")
    meta_parts.append(f"Forks `{data.get('repeats', 1)}`")
    if env.get("cpu"):
        meta_parts.append(f"CPU `{env['cpu']}`")

    lines = [
        f"## {suite_title} (`{version}`)",
        "",
        " • ".join(meta_parts),
        "",
        f"![{suite_title} Normalized vs OpenJDK {java_ver} C2]({graphs_rel}/{suite}_normalized_vs_c2.svg)",
        "",
    ]

    if has_c1:
        lines += [
            f"| Workload | Ristretto JIT (ms) | OpenJDK {java_ver} C2 (ms) | OpenJDK {java_ver} C1 (ms) | Ristretto vs C2 | Slowdown vs C2 | Ristretto RSS |",
            "|---|---:|---:|---:|---:|---:|---:|",
        ]
    else:
        lines += [
            f"| Workload | Ristretto JIT (ms) | OpenJDK {java_ver} C2 (ms) | Ristretto vs C2 | Slowdown vs C2 | Ristretto RSS |",
            "|---|---:|---:|---:|---:|---:|",
        ]

    for wl in workloads:
        rj = by_key.get((wl, "ristretto-jit"))
        c2 = by_key.get((wl, "openjdk-c2"))
        c1 = by_key.get((wl, "openjdk-c1"))
        pct_c2 = rj.get("pct_of_baseline") if rj else None
        slow_c2 = rj.get("slowdown_vs_baseline") if rj else None
        rss = rj.get("peak_rss_mib") if rj else None
        if has_c1:
            lines.append(
                f"| `{wl}` | **{_fmt_ms(rj['steady_median_ms'] if rj else None)}** | "
                f"{_fmt_ms(c2['steady_median_ms'] if c2 else None)} | "
                f"{_fmt_ms(c1['steady_median_ms'] if c1 else None)} | "
                f"**{_fmt_pct(pct_c2)}** | {_fmt_x(slow_c2)} | {_fmt_mib(rss)} |"
            )
        else:
            lines.append(
                f"| `{wl}` | **{_fmt_ms(rj['steady_median_ms'] if rj else None)}** | "
                f"{_fmt_ms(c2['steady_median_ms'] if c2 else None)} | "
                f"**{_fmt_pct(pct_c2)}** | {_fmt_x(slow_c2)} | {_fmt_mib(rss)} |"
            )

    gm = r_sum.get("suite_geomean_pct")
    c1_gm = c1_sum.get("suite_geomean_pct")
    measured_n = r_sum.get("workloads_measured", 0)
    total_n = r_sum.get("workloads_total", len(workloads))
    gm_slow = (100.0 / gm) if gm else None
    med_rss = r_sum.get("median_peak_rss_mib")
    if has_c1:
        lines.append(
            f"| **{suite_title} Geomean ({measured_n}/{total_n})** | — | — | {_fmt_pct(c1_gm)} | "
            f"**{_fmt_pct(gm)}** | {_fmt_x(gm_slow)} | {_fmt_mib(med_rss)} |"
        )
    else:
        lines.append(
            f"| **{suite_title} Geomean ({measured_n}/{total_n})** | — | — | "
            f"**{_fmt_pct(gm)}** | {_fmt_x(gm_slow)} | {_fmt_mib(med_rss)} |"
        )

    if med_rss is not None or c2_sum.get("median_peak_rss_mib") is not None:
        lines += [
            "",
            f"![{suite_title} Peak RSS Memory]({graphs_rel}/{suite}_memory_peak_rss.svg)",
            "",
        ]
    else:
        lines.append("")
    return lines


def _render_jmh_section(data: dict, graphs_rel: str) -> list[str]:
    java_ver = str(data.get("java_version", "25"))
    env = data.get("environment") or {}
    rows = list(data.get("results") or [])
    cat_summary = data.get("category_summary") or {}

    by_cat: dict[str, list[dict]] = {}
    for r in rows:
        by_cat.setdefault(str(r.get("category") or "other"), []).append(r)

    ordered_cats = [c for c in JMH_CATEGORY_ORDER if c in by_cat]
    for c in by_cat:
        if c not in ordered_cats:
            ordered_cats.append(c)

    lines = [
        f"## JMH Subsystem Benchmarks (Java `{java_ver}`)",
        "",
        f"Java `{java_ver}` • Heap `{data.get('heap_mib', env.get('heap_mib', '?'))} MiB`"
        + (f" • CPU `{env['cpu']}`" if env.get("cpu") else "")
        + ". Grouped by subsystem category with **per-category geometric means only** (no cross-version pooled geomean).",
        "",
        f"![JMH Subsystem Benchmarks vs OpenJDK {java_ver} C2]({graphs_rel}/jmh_subsystem_vs_c2.svg)",
        "",
    ]

    for cat in ordered_cats:
        label = JMH_CATEGORY_LABELS.get(cat, cat)
        cs = cat_summary.get(cat, {})
        lines += [
            f"### {label}",
            "",
            f"| Benchmark | Ristretto | OpenJDK {java_ver} C2 | Unit | Ristretto vs C2 |",
            "|---|---:|---:|---|---:|",
        ]
        for r in by_cat[cat]:
            method = str(r.get("method") or str(r.get("benchmark", "")).split(".")[-1])
            r_score = f"{float(r['ristretto_score']):,.2f}" if r.get("ristretto_score") is not None else "—"
            o_score = f"{float(r['openjdk_score']):,.2f}" if r.get("openjdk_score") is not None else "—"
            unit = str(r.get("unit", ""))
            pct = _fmt_pct(r.get("pct_of_openjdk"))
            lines.append(f"| `{method}` | **{r_score}** | {o_score} | `{unit}` | **{pct}** |")
        lines.append(
            f"| **Category Geomean ({cs.get('benchmarks_measured', len(by_cat[cat]))})** | — | — | — | "
            f"**{_fmt_pct(cs.get('geomean_pct'))}** |"
        )
        lines.append("")
    return lines


def build_app_markdown(
    *,
    dacapo: dict | None = None,
    renaissance: dict | None = None,
    jmh: dict | None = None,
    include_overview: bool = False,
    graphs_rel: str = "results/graphs",
) -> str:
    lines: list[str] = [
        "# Ristretto Application & Subsystem Performance Benchmarks",
        "",
        "Real-world application suites (**DaCapo 23.11 Chopin**, **Renaissance 0.16**) and Java LTS "
        "subsystem microbenchmarks (**JMH 1.37**) comparing **Ristretto** against **OpenJDK**.",
        "",
        "Each suite reports its own independent geometric mean (and JMH reports per-category geometric "
        "means only) rather than pooling heterogeneous workloads into the AWFY + SciMark 2.0 compute geomean.",
        "",
    ]

    if include_overview:
        lines += [
            "## Per-Suite Geometric Mean Overview",
            "",
            f"![Per-Suite Geometric Mean Overview]({graphs_rel}/suite_overview.svg)",
            "",
            "---",
            "",
        ]

    if dacapo:
        lines.extend(_render_app_suite_section(dacapo, graphs_rel))
        lines.extend(["---", ""])
    if renaissance:
        lines.extend(_render_app_suite_section(renaissance, graphs_rel))
        lines.extend(["---", ""])
    if jmh:
        lines.extend(_render_jmh_section(jmh, graphs_rel))

    return "\n".join(lines).rstrip() + "\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Render Markdown report for DaCapo, Renaissance, and JMH suites")
    parser.add_argument("--dacapo", type=Path, default=None)
    parser.add_argument("--renaissance", type=Path, default=None)
    parser.add_argument("--jmh", type=Path, default=None)
    parser.add_argument("--include-overview", action="store_true")
    parser.add_argument("--graphs-rel", type=str, default="results/graphs")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)

    dac = json.loads(args.dacapo.read_text(encoding="utf-8")) if args.dacapo and args.dacapo.is_file() else None
    ren = json.loads(args.renaissance.read_text(encoding="utf-8")) if args.renaissance and args.renaissance.is_file() else None
    jmh = json.loads(args.jmh.read_text(encoding="utf-8")) if args.jmh and args.jmh.is_file() else None
    if not (dac or ren or jmh):
        parser.error("Provide at least one of --dacapo, --renaissance, or --jmh")

    md = build_app_markdown(
        dacapo=dac,
        renaissance=ren,
        jmh=jmh,
        include_overview=args.include_overview,
        graphs_rel=args.graphs_rel,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(md, encoding="utf-8")
    print(f"Rendered {args.output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
