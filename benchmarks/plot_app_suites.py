#!/usr/bin/env python3
"""Render deterministic Okabe-Ito SVG comparison charts for DaCapo, Renaissance,
JMH subsystem benchmarks, and a side-by-side Suite-Level Overview.

Pure Python 3.11+ standard library (`xml.etree.ElementTree`, `json`, `math`, `hashlib`) —
zero external plotting dependencies. Mirrors `benchmarks/standard/plot_openjdk_comparison.py`
aesthetics while keeping each suite's geometric mean strictly separated rather than pooling
heterogeneous suites into a single unweighted overall geomean.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import xml.etree.ElementTree as ET

FONT_FAMILY = "system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif"

RUNTIME_META: dict[str, tuple[str, str, bool]] = {
    "ristretto-jit": ("Ristretto Immix JIT", "#0072b2", True),
    "openjdk-c2": ("OpenJDK C2 (Default)", "#e69f00", False),
    "openjdk-c1": ("OpenJDK C1 (Tier 1)", "#009e73", False),
}

SUITE_TITLES: dict[str, str] = {
    "dacapo": "DaCapo Chopin",
    "renaissance": "Renaissance",
    "jmh": "JMH Subsystems",
}

JMH_CATEGORY_ORDER: tuple[str, ...] = (
    "runtime-primitives",
    "varhandle",
    "io-crypto-http",
    "vector-api",
    "concurrency-vthreads",
    "ffm-memory",
)

JMH_CATEGORY_LABELS: dict[str, str] = {
    "runtime-primitives": "Runtime Primitives (Java 8+)",
    "varhandle": "VarHandle Memory Ordering (Java 11+)",
    "io-crypto-http": "I/O, Crypto & HTTP (Java 11+)",
    "vector-api": "Vector API SIMD (Java 17+)",
    "concurrency-vthreads": "Concurrency & Virtual Threads (Java 21+)",
    "ffm-memory": "FFM & Memory (Java 25)",
}


def add_el(parent: ET.Element, tag: str, text: str | None = None, **attrs: object) -> ET.Element:
    el = ET.SubElement(parent, tag, {k.replace("_", "-"): str(v) for k, v in attrs.items()})
    if text is not None:
        el.text = text
    return el


def runtime_label(rt: str, java_version: str | None = None) -> str:
    base = RUNTIME_META.get(rt, (rt, "#444444", False))[0]
    if java_version and rt.startswith("openjdk-"):
        return base.replace("OpenJDK ", f"OpenJDK {java_version} ")
    return base


def runtime_color(rt: str) -> str:
    return RUNTIME_META.get(rt, (rt, "#444444", False))[1]


def is_highlight(rt: str) -> bool:
    return RUNTIME_META.get(rt, (rt, "#444444", False))[2]


def fmt_pct(val: float) -> str:
    if val >= 100.0:
        return f"{val:.0f}%"
    if val >= 10.0:
        return f"{val:.1f}%"
    return f"{val:.2f}%"


def nice_ticks_linear(max_val: float, count: int = 5) -> list[float]:
    if max_val <= 0:
        return [0.0, 1.0]
    raw = max_val / count
    exp = 10 ** math.floor(math.log10(raw))
    step = next(m * exp for m in (1, 2, 2.5, 5, 10) if m * exp >= raw)
    top = math.ceil(max_val / step) * step
    ticks: list[float] = []
    cur = 0.0
    while cur <= top + step * 1e-6:
        ticks.append(round(cur, 6))
        cur += step
    return ticks


def make_canvas(width: int, height: int, title: str, subtitle: str) -> ET.Element:
    svg = ET.Element(
        "svg",
        xmlns="http://www.w3.org/2000/svg",
        attrib={
            "width": str(width),
            "height": str(height),
            "viewBox": f"0 0 {width} {height}",
            "font-family": FONT_FAMILY,
        },
    )
    add_el(svg, "title", title)
    add_el(
        svg,
        "rect",
        x=0,
        y=0,
        width=width,
        height=height,
        rx=10,
        fill="#ffffff",
        stroke="#e2e8f0",
        stroke_width=1,
    )
    add_el(svg, "text", title, x=24, y=34, font_size=18, font_weight="700", fill="#0f172a")
    add_el(svg, "text", subtitle, x=24, y=54, font_size=12, fill="#475569")
    return svg


def draw_legend(
    svg: ET.Element,
    runtimes: list[str],
    x_start: float,
    y_start: float,
    max_width: float,
    java_version: str | None = None,
) -> float:
    x, y = x_start, y_start
    for rt in runtimes:
        label = runtime_label(rt, java_version=java_version)
        item_w = 22 + len(label) * 6.8 + 18
        if x + item_w > x_start + max_width and x > x_start:
            x = x_start
            y += 20
        color = runtime_color(rt)
        if is_highlight(rt):
            add_el(
                svg,
                "rect",
                x=x,
                y=y - 10,
                width=14,
                height=12,
                rx=2,
                fill=color,
                stroke="#0f172a",
                stroke_width=1.2,
            )
            add_el(svg, "text", label, x=x + 20, y=y, font_size=11.5, font_weight="700", fill="#0f172a")
        else:
            add_el(svg, "rect", x=x, y=y - 10, width=14, height=12, rx=2, fill=color)
            add_el(svg, "text", label, x=x + 20, y=y, font_size=11.5, fill="#334155")
        x += item_w
    return y + 14


def _app_footer(data: dict) -> str:
    env = data.get("environment") or {}
    cpu = env.get("cpu", "unknown CPU")
    os_name = env.get("os", "")
    heap = data.get("heap_mib") or env.get("heap_mib", "?")
    repeats = data.get("repeats", 1)
    java_ver = data.get("java_version", "25")
    parts = [f"Host: {cpu}" + (f" ({os_name})" if os_name else ""), f"Java {java_ver}", f"{heap} MiB heap"]
    if data.get("size"):
        parts.append(f"size={data['size']}")
    if data.get("iterations") is not None:
        parts.append(f"{data['iterations']} iters")
    elif data.get("repetitions") is not None:
        parts.append(f"{data['repetitions']} reps")
    parts.append(f"{repeats} fork(s) (median)")
    return " • ".join(parts)


def render_app_normalized_chart(data: dict) -> ET.Element:
    """Horizontal bar chart of % of baseline across DaCapo or Renaissance workloads
    with a dedicated per-suite geometric mean summary panel."""
    suite = str(data.get("suite", "app"))
    version = str(data.get("version", ""))
    java_ver = str(data.get("java_version", "25"))
    baseline_rt = str(data.get("baseline_runtime", "openjdk-c2"))
    runtimes = list(data.get("runtimes") or ["ristretto-jit", baseline_rt])
    plot_runtimes = [rt for rt in runtimes if rt != baseline_rt] or ["ristretto-jit"]
    workloads = list(data.get("workloads") or [])
    groups = data.get("groups") or []
    by_key = {(g["workload"], g["runtime"]): g for g in groups}
    if not workloads:
        seen: list[str] = []
        for g in groups:
            if g["workload"] not in seen:
                seen.append(g["workload"])
        workloads = seen

    suite_title = SUITE_TITLES.get(suite, suite.title())
    size_note = f", size={data['size']}" if data.get("size") else ""
    summary_r = (data.get("summary_by_runtime") or {}).get(plot_runtimes[0], {})
    measured_n = summary_r.get("workloads_measured", len(workloads))
    total_n = summary_r.get("workloads_total", len(workloads))
    count_label = f"{measured_n}/{total_n}" if measured_n != total_n else str(total_n)

    title = f"{suite_title} ({version}) vs. OpenJDK {java_ver} C2 (% of OpenJDK C2)"
    subtitle = (
        f"Application suite steady-state speed ({count_label} workloads{size_note}) "
        f"relative to OpenJDK {java_ver} C2 = 100% (higher is better)"
    )

    items: list[tuple[str, dict[str, float | None]]] = []
    for wl in workloads:
        vals: dict[str, float | None] = {}
        for rt in plot_runtimes:
            g = by_key.get((wl, rt))
            vals[rt] = float(g["pct_of_baseline"]) if (g and g.get("pct_of_baseline") is not None) else None
        items.append((wl, vals))

    gm_vals: dict[str, float | None] = {}
    for rt in plot_runtimes:
        s = (data.get("summary_by_runtime") or {}).get(rt, {})
        gm_vals[rt] = float(s["suite_geomean_pct"]) if s.get("suite_geomean_pct") is not None else None

    sections: list[tuple[str, list[tuple[str, dict[str, float | None]]], bool]] = [
        (f"{suite_title} Workloads ({count_label})", items, False),
        (f"{suite_title} Geometric Mean", [(f"{suite_title} Geomean", gm_vals)], True),
    ]

    all_vals = [
        v
        for _, sec_items, _ in sections
        for _, vals in sec_items
        for v in vals.values()
        if v is not None
    ]
    max_pct = max([105.0, *(all_vals or [100.0])])
    ticks = nice_ticks_linear(max_pct * 1.08, count=6)
    hi_val = max(ticks[-1], 100.0)

    width = 1060
    label_col_w = 195
    plot_left = 24 + label_col_w
    plot_right = width - 115
    plot_w = plot_right - plot_left

    bar_h = 14
    bar_gap = 3
    row_pad = 8
    row_h = len(plot_runtimes) * (bar_h + bar_gap) - bar_gap + row_pad
    sec_header_h = 26
    sec_gap = 14
    legend_y = 78
    body_top_start = 116

    total_body_h = sum(sec_header_h + len(sec_items) * row_h + 10 + sec_gap for _, sec_items, _ in sections)
    height = int(body_top_start + total_body_h + 52)

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, [*plot_runtimes, baseline_rt], 24, legend_y, width - 48, java_version=java_ver)

    def x_pos(val: float) -> float:
        return plot_left + plot_w * (max(0.0, min(val, hi_val)) / hi_val)

    y_cur = body_top_start
    for sec_title, sec_items, is_summary in sections:
        panel_h = sec_header_h + len(sec_items) * row_h + 8
        add_el(
            svg,
            "rect",
            x=16,
            y=y_cur,
            width=width - 32,
            height=panel_h,
            rx=6,
            fill="#eff6ff" if is_summary else "#f8fafc",
            stroke="#93c5fd" if is_summary else "#e2e8f0",
            stroke_width=1.2 if is_summary else 1,
        )
        add_el(svg, "text", sec_title, x=28, y=y_cur + 18, font_size=12.5, font_weight="700", fill="#0f172a")

        grid_top = y_cur + sec_header_h
        grid_bottom = y_cur + panel_h - 6
        for t in ticks:
            tx = x_pos(t)
            add_el(
                svg,
                "line",
                x1=f"{tx:.2f}",
                x2=f"{tx:.2f}",
                y1=grid_top,
                y2=grid_bottom,
                stroke="#cbd5e1",
                stroke_width=0.7,
                stroke_dasharray="3,3" if t > 0 else "none",
            )
        x100 = x_pos(100.0)
        add_el(
            svg,
            "line",
            x1=f"{x100:.2f}",
            x2=f"{x100:.2f}",
            y1=grid_top - 2,
            y2=grid_bottom,
            stroke=runtime_color(baseline_rt),
            stroke_width=1.6,
            stroke_dasharray="5,3",
        )

        row_y = grid_top + 2
        for wname, vals in sec_items:
            mid_y = row_y + (len(plot_runtimes) * (bar_h + bar_gap) - bar_gap) / 2.0
            add_el(
                svg,
                "text",
                wname,
                x=plot_left - 10,
                y=f"{mid_y + 4:.1f}",
                font_size=11.5,
                font_weight="700" if is_summary else "500",
                fill="#0f172a",
                text_anchor="end",
            )
            for idx_rt, rt in enumerate(plot_runtimes):
                by = row_y + idx_rt * (bar_h + bar_gap)
                v = vals.get(rt)
                if v is None:
                    add_el(
                        svg,
                        "text",
                        "n/a",
                        x=plot_left + 6,
                        y=f"{by + bar_h - 2:.1f}",
                        font_size=9.5,
                        fill="#dc2626",
                        font_style="italic",
                    )
                    continue
                bw = max(2.0, x_pos(v) - plot_left)
                hi = is_highlight(rt)
                add_el(
                    svg,
                    "rect",
                    x=f"{plot_left:.2f}",
                    y=f"{by:.2f}",
                    width=f"{bw:.2f}",
                    height=bar_h,
                    rx=2.5,
                    fill=runtime_color(rt),
                    fill_opacity=0.92 if hi else 0.78,
                    stroke="#0f172a" if hi else "none",
                    stroke_width=1.0 if hi else 0,
                )
                add_el(
                    svg,
                    "text",
                    fmt_pct(v),
                    x=f"{plot_left + bw + 6:.2f}",
                    y=f"{by + bar_h - 2.5:.1f}",
                    font_size=10,
                    font_weight="700" if hi else "400",
                    fill="#0f172a" if hi else "#475569",
                )
            row_y += row_h
        y_cur += panel_h + sec_gap

    axis_y = y_cur - sec_gap + 14
    for t in ticks:
        tx = x_pos(t)
        add_el(svg, "text", f"{t:.0f}%", x=f"{tx:.2f}", y=axis_y, font_size=10.5, fill="#475569", text_anchor="middle")
    add_el(
        svg,
        "text",
        f"100% ({runtime_label(baseline_rt, java_version=java_ver)})",
        x=f"{x_pos(100.0):.2f}",
        y=body_top_start - 5,
        font_size=10,
        font_weight="700",
        fill=runtime_color(baseline_rt),
        text_anchor="middle",
    )
    add_el(svg, "text", _app_footer(data), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def render_app_peak_rss_chart(data: dict) -> ET.Element | None:
    """Whole-process Peak RSS (MiB) grouped horizontal bar chart for DaCapo / Renaissance."""
    suite = str(data.get("suite", "app"))
    version = str(data.get("version", ""))
    java_ver = str(data.get("java_version", "25"))
    runtimes = list(data.get("runtimes") or ["ristretto-jit", "openjdk-c2"])
    workloads = list(data.get("workloads") or [])
    groups = data.get("groups") or []
    by_key = {(g["workload"], g["runtime"]): g for g in groups}
    if not workloads:
        workloads = list(dict.fromkeys(g["workload"] for g in groups))

    rows_data: list[tuple[str, dict[str, float | None], bool]] = []
    for wl in workloads:
        vals: dict[str, float | None] = {}
        for rt in runtimes:
            g = by_key.get((wl, rt))
            vals[rt] = float(g["peak_rss_mib"]) if (g and g.get("peak_rss_mib") is not None) else None
        rows_data.append((wl, vals, False))

    med_vals: dict[str, float | None] = {}
    for rt in runtimes:
        s = (data.get("summary_by_runtime") or {}).get(rt, {})
        med_vals[rt] = float(s["median_peak_rss_mib"]) if s.get("median_peak_rss_mib") is not None else None
    rows_data.append(("Suite Median RSS", med_vals, True))

    all_vals = [v for _, vals, _ in rows_data for v in vals.values() if v is not None]
    if not all_vals:
        return None

    suite_title = SUITE_TITLES.get(suite, suite.title())
    heap = data.get("heap_mib") or (data.get("environment") or {}).get("heap_mib", "?")
    title = f"Whole-Process Peak RSS Memory — {suite_title} ({version}) (MiB, lower is better)"
    subtitle = f"Includes VM binary, JIT/GC metadata, and {heap} MiB managed heap limit"

    ticks = nice_ticks_linear(max(all_vals) * 1.12, count=6)
    hi_val = ticks[-1]

    width = 1040
    label_col_w = 185
    plot_left = 24 + label_col_w
    plot_right = width - 95
    plot_w = plot_right - plot_left

    bar_h = 10
    bar_gap = 2
    row_pad = 8
    row_h = len(runtimes) * (bar_h + bar_gap) - bar_gap + row_pad
    body_top = 114
    body_h = len(rows_data) * row_h + 12
    height = int(body_top + body_h + 52)

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, runtimes, 24, 78, width - 48, java_version=java_ver)

    add_el(
        svg,
        "rect",
        x=16,
        y=body_top - 6,
        width=width - 32,
        height=body_h,
        rx=6,
        fill="#f8fafc",
        stroke="#e2e8f0",
        stroke_width=1,
    )

    def x_pos(val: float) -> float:
        return plot_left + plot_w * (max(0.0, val) / hi_val)

    for t in ticks:
        tx = x_pos(t)
        add_el(
            svg,
            "line",
            x1=f"{tx:.2f}",
            x2=f"{tx:.2f}",
            y1=body_top - 2,
            y2=body_top + body_h - 10,
            stroke="#cbd5e1",
            stroke_width=0.7,
            stroke_dasharray="3,3" if t > 0 else "none",
        )
        add_el(
            svg,
            "text",
            f"{t:.0f} MiB",
            x=f"{tx:.2f}",
            y=body_top + body_h + 10,
            font_size=10,
            fill="#475569",
            text_anchor="middle",
        )

    y_cur = body_top + 2
    for label, vals, is_med in rows_data:
        if is_med:
            add_el(svg, "line", x1=24, x2=width - 24, y1=y_cur - 4, y2=y_cur - 4, stroke="#94a3b8", stroke_width=1)
        mid_y = y_cur + (len(runtimes) * (bar_h + bar_gap) - bar_gap) / 2.0
        add_el(
            svg,
            "text",
            label,
            x=plot_left - 10,
            y=f"{mid_y + 3.5:.1f}",
            font_size=11,
            font_weight="700" if is_med else "500",
            fill="#0f172a",
            text_anchor="end",
        )
        for idx_rt, rt in enumerate(runtimes):
            by = y_cur + idx_rt * (bar_h + bar_gap)
            v = vals.get(rt)
            if v is None:
                continue
            bw = max(2.0, x_pos(v) - plot_left)
            hi = is_highlight(rt)
            add_el(
                svg,
                "rect",
                x=f"{plot_left:.2f}",
                y=f"{by:.2f}",
                width=f"{bw:.2f}",
                height=bar_h,
                rx=2,
                fill=runtime_color(rt),
                fill_opacity=0.92 if hi else 0.78,
                stroke="#0f172a" if hi else "none",
                stroke_width=0.9 if hi else 0,
            )
            add_el(
                svg,
                "text",
                f"{v:.1f}",
                x=f"{plot_left + bw + 5:.2f}",
                y=f"{by + bar_h - 1:.1f}",
                font_size=9,
                font_weight="700" if hi else "400",
                fill="#0f172a" if hi else "#475569",
            )
        y_cur += row_h

    add_el(svg, "text", _app_footer(data), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def render_jmh_chart(data: dict) -> ET.Element:
    """Horizontal bar chart of JMH subsystem benchmarks grouped by subsystem category,
    showing per-category geometric means and explicitly NO pooled cross-version overall geomean."""
    java_ver = str(data.get("java_version", "25"))
    rows = list(data.get("results") or [])
    cat_summary = data.get("category_summary") or {}
    has_c1 = any(r.get("c1_pct_of_openjdk") is not None for r in rows)
    plot_runtimes = ["ristretto-jit", "openjdk-c1"] if has_c1 else ["ristretto-jit"]

    # Group rows by category in canonical order, plus any custom categories at the end.
    by_cat: dict[str, list[dict]] = {}
    for r in rows:
        cat = str(r.get("category") or "other")
        by_cat.setdefault(cat, []).append(r)

    ordered_cats = [c for c in JMH_CATEGORY_ORDER if c in by_cat]
    for c in by_cat:
        if c not in ordered_cats:
            ordered_cats.append(c)

    sections: list[tuple[str, list[tuple[str, dict[str, float | None], bool]]]] = []
    for cat in ordered_cats:
        cat_label = JMH_CATEGORY_LABELS.get(cat, cat)
        sec_items: list[tuple[str, dict[str, float | None], bool]] = []
        for r in by_cat[cat]:
            short_name = str(r.get("method") or str(r.get("benchmark", "")).split(".")[-1])
            vals: dict[str, float | None] = {
                "ristretto-jit": float(r["pct_of_openjdk"]) if r.get("pct_of_openjdk") is not None else None,
            }
            if has_c1:
                vals["openjdk-c1"] = (
                    float(r["c1_pct_of_openjdk"]) if r.get("c1_pct_of_openjdk") is not None else None
                )
            sec_items.append((short_name, vals, False))

        cs = cat_summary.get(cat, {})
        gm_vals: dict[str, float | None] = {
            "ristretto-jit": float(cs["geomean_pct"]) if cs.get("geomean_pct") is not None else None,
        }
        if has_c1:
            gm_vals["openjdk-c1"] = float(cs["c1_geomean_pct"]) if cs.get("c1_geomean_pct") is not None else None
        sec_items.append(("Category Geomean", gm_vals, True))
        sections.append((cat_label, sec_items))

    all_vals = [
        v
        for _, sec_items in sections
        for _, vals, _ in sec_items
        for v in vals.values()
        if v is not None
    ]
    max_pct = max([105.0, *(all_vals or [100.0])])
    ticks = nice_ticks_linear(max_pct * 1.08, count=6)
    hi_val = max(ticks[-1], 100.0)

    width = 1120
    label_col_w = 245
    plot_left = 24 + label_col_w
    plot_right = width - 115
    plot_w = plot_right - plot_left

    bar_h = 13
    bar_gap = 3
    row_pad = 7
    row_h = len(plot_runtimes) * (bar_h + bar_gap) - bar_gap + row_pad
    sec_header_h = 26
    sec_gap = 14
    legend_y = 78
    body_top_start = 116

    total_body_h = sum(sec_header_h + len(sec_items) * row_h + 10 + sec_gap for _, sec_items in sections)
    height = int(body_top_start + total_body_h + 52)

    title = f"JMH Subsystem Benchmarks — Java {java_ver} (% of OpenJDK {java_ver} C2)"
    subtitle = (
        f"Per-subsystem steady-state speed relative to OpenJDK {java_ver} C2 = 100% (higher is better; "
        "per-category geomeans only — not pooled across Java versions)"
    )
    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, [*plot_runtimes, "openjdk-c2"], 24, legend_y, width - 48, java_version=java_ver)

    def x_pos(val: float) -> float:
        return plot_left + plot_w * (max(0.0, min(val, hi_val)) / hi_val)

    y_cur = body_top_start
    for sec_title, sec_items in sections:
        panel_h = sec_header_h + len(sec_items) * row_h + 8
        add_el(
            svg,
            "rect",
            x=16,
            y=y_cur,
            width=width - 32,
            height=panel_h,
            rx=6,
            fill="#f8fafc",
            stroke="#e2e8f0",
            stroke_width=1,
        )
        add_el(svg, "text", sec_title, x=28, y=y_cur + 18, font_size=12.5, font_weight="700", fill="#0f172a")

        grid_top = y_cur + sec_header_h
        grid_bottom = y_cur + panel_h - 6
        for t in ticks:
            tx = x_pos(t)
            add_el(
                svg,
                "line",
                x1=f"{tx:.2f}",
                x2=f"{tx:.2f}",
                y1=grid_top,
                y2=grid_bottom,
                stroke="#cbd5e1",
                stroke_width=0.7,
                stroke_dasharray="3,3" if t > 0 else "none",
            )
        x100 = x_pos(100.0)
        add_el(
            svg,
            "line",
            x1=f"{x100:.2f}",
            x2=f"{x100:.2f}",
            y1=grid_top - 2,
            y2=grid_bottom,
            stroke=runtime_color("openjdk-c2"),
            stroke_width=1.6,
            stroke_dasharray="5,3",
        )

        row_y = grid_top + 2
        for mname, vals, is_gm in sec_items:
            if is_gm:
                add_el(
                    svg,
                    "rect",
                    x=22,
                    y=f"{row_y - 2:.1f}",
                    width=width - 44,
                    height=f"{row_h - 2:.1f}",
                    rx=4,
                    fill="#eff6ff",
                    stroke="#bfdbfe",
                    stroke_width=0.8,
                )
            mid_y = row_y + (len(plot_runtimes) * (bar_h + bar_gap) - bar_gap) / 2.0
            add_el(
                svg,
                "text",
                mname,
                x=plot_left - 10,
                y=f"{mid_y + 4:.1f}",
                font_size=11,
                font_weight="700" if is_gm else "500",
                fill="#0f172a",
                text_anchor="end",
            )
            for idx_rt, rt in enumerate(plot_runtimes):
                by = row_y + idx_rt * (bar_h + bar_gap)
                v = vals.get(rt)
                if v is None:
                    add_el(
                        svg,
                        "text",
                        "n/a",
                        x=plot_left + 6,
                        y=f"{by + bar_h - 2:.1f}",
                        font_size=9.5,
                        fill="#dc2626",
                        font_style="italic",
                    )
                    continue
                bw = max(2.0, x_pos(v) - plot_left)
                hi = is_highlight(rt)
                add_el(
                    svg,
                    "rect",
                    x=f"{plot_left:.2f}",
                    y=f"{by:.2f}",
                    width=f"{bw:.2f}",
                    height=bar_h,
                    rx=2.5,
                    fill=runtime_color(rt),
                    fill_opacity=0.92 if hi else 0.78,
                    stroke="#0f172a" if hi else "none",
                    stroke_width=1.0 if hi else 0,
                )
                add_el(
                    svg,
                    "text",
                    fmt_pct(v),
                    x=f"{plot_left + bw + 6:.2f}",
                    y=f"{by + bar_h - 2.5:.1f}",
                    font_size=10,
                    font_weight="700" if (hi or is_gm) else "400",
                    fill="#0f172a" if (hi or is_gm) else "#475569",
                )
            row_y += row_h
        y_cur += panel_h + sec_gap

    axis_y = y_cur - sec_gap + 14
    for t in ticks:
        tx = x_pos(t)
        add_el(svg, "text", f"{t:.0f}%", x=f"{tx:.2f}", y=axis_y, font_size=10.5, fill="#475569", text_anchor="middle")
    add_el(
        svg,
        "text",
        f"100% ({runtime_label('openjdk-c2', java_version=java_ver)})",
        x=f"{x_pos(100.0):.2f}",
        y=body_top_start - 5,
        font_size=10,
        font_weight="700",
        fill=runtime_color("openjdk-c2"),
        text_anchor="middle",
    )
    env = data.get("environment") or {}
    cpu = env.get("cpu", "unknown CPU")
    os_name = env.get("os", "")
    heap = data.get("heap_mib") or env.get("heap_mib", "?")
    footer = (
        f"Host: {cpu}" + (f" ({os_name})" if os_name else "")
        + f" • Java {java_ver} • {heap} MiB heap • JMH AverageTime (ratio = OpenJDK / Ristretto)"
    )
    add_el(svg, "text", footer, x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def render_suite_overview_chart(
    *,
    standard_data: dict | None = None,
    dacapo_data: dict | None = None,
    renaissance_data: dict | None = None,
) -> ET.Element:
    """Side-by-side grouped vertical bar chart comparing per-suite geometric means
    (AWFY Micro, AWFY Macro, SciMark 2.0, DaCapo, Renaissance) WITHOUT collapsing
    them into a combined unweighted overall geometric mean."""
    columns: list[tuple[str, dict[str, float | None]]] = []
    hosts_seen: set[str] = set()
    java_vers: set[str] = set()
    runtimes_present: list[str] = []

    def _register_runtimes(rts: list[str]) -> None:
        for rt in rts:
            if rt not in runtimes_present:
                runtimes_present.append(rt)

    if standard_data:
        std_sum = standard_data.get("summary_by_runtime") or {}
        std_rts = [rt for rt in ("ristretto-jit", "openjdk-c2", "openjdk-c1") if rt in std_sum]
        _register_runtimes(std_rts)
        env = standard_data.get("environment") or {}
        if env.get("cpu"):
            hosts_seen.add(str(env["cpu"]))
        java_text = str(env.get("java") or "")
        m_ver = re.search(r'version\s+"(?:1\.)?(\d+)', java_text)
        java_vers.add(m_ver.group(1) if m_ver else "25")
        for cat_key, label in (
            ("awfy-micro", "AWFY Micro (9)"),
            ("awfy-macro", "AWFY Macro (5)"),
            ("scimark2", "SciMark 2.0 (5)"),
        ):
            vals = {
                rt: (
                    float(std_sum[rt]["category_geomean_pct"][cat_key])
                    if std_sum.get(rt, {}).get("category_geomean_pct", {}).get(cat_key) is not None
                    else None
                )
                for rt in std_rts
            }
            columns.append((label, vals))

    for suite_data, base_label in ((dacapo_data, "DaCapo"), (renaissance_data, "Renaissance")):
        if not suite_data:
            continue
        s_sum = suite_data.get("summary_by_runtime") or {}
        s_rts = [rt for rt in ("ristretto-jit", "openjdk-c2", "openjdk-c1") if rt in s_sum]
        _register_runtimes(s_rts)
        env = suite_data.get("environment") or {}
        if env.get("cpu"):
            hosts_seen.add(str(env["cpu"]))
        if suite_data.get("java_version"):
            java_vers.add(str(suite_data["java_version"]))
        r_info = s_sum.get("ristretto-jit", {})
        n_meas = r_info.get("workloads_measured")
        label = f"{base_label} ({n_meas})" if n_meas else base_label
        vals = {
            rt: (
                float(s_sum[rt]["suite_geomean_pct"])
                if s_sum.get(rt, {}).get("suite_geomean_pct") is not None
                else None
            )
            for rt in s_rts
        }
        columns.append((label, vals))

    if not columns:
        raise ValueError("At least one suite dataset (standard, dacapo, or renaissance) is required")

    runtimes = [rt for rt in ("ristretto-jit", "openjdk-c2", "openjdk-c1") if rt in runtimes_present]
    java_ver_label = next(iter(java_vers)) if len(java_vers) == 1 else None

    title = "Per-Suite Geometric Mean Overview (% of OpenJDK C2 — Separate Suites)"
    subtitle = (
        "Each suite reports its own independent geometric mean relative to OpenJDK C2 = 100% "
        "(higher is better; suites are not pooled)"
    )

    width = max(960, 180 + len(columns) * 165)
    height = 470
    plot_left = 74
    plot_right = width - 36
    plot_top = 118
    plot_bottom = height - 80
    plot_w = plot_right - plot_left
    plot_h = plot_bottom - plot_top

    vals_all = [100.0]
    for _, col_vals in columns:
        for v in col_vals.values():
            if v is not None:
                vals_all.append(v)

    ticks = nice_ticks_linear(max(vals_all) * 1.12, count=5)
    hi_val = max(ticks[-1], 100.0)

    def y_pos(val: float) -> float:
        return plot_bottom - plot_h * (max(0.0, val) / hi_val)

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, runtimes, 24, 78, width - 48, java_version=java_ver_label)

    add_el(
        svg,
        "rect",
        x=plot_left,
        y=plot_top,
        width=plot_w,
        height=plot_h,
        rx=4,
        fill="#f8fafc",
        stroke="#e2e8f0",
        stroke_width=1,
    )

    for t in ticks:
        ty = y_pos(t)
        add_el(
            svg,
            "line",
            x1=plot_left,
            x2=plot_right,
            y1=f"{ty:.2f}",
            y2=f"{ty:.2f}",
            stroke="#cbd5e1",
            stroke_width=0.8,
            stroke_dasharray="3,3" if t > 0 else "none",
        )
        add_el(
            svg,
            "text",
            f"{t:.0f}%",
            x=plot_left - 10,
            y=f"{ty + 4:.1f}",
            font_size=10.5,
            fill="#475569",
            text_anchor="end",
        )

    y100 = y_pos(100.0)
    add_el(
        svg,
        "line",
        x1=plot_left,
        x2=plot_right,
        y1=f"{y100:.2f}",
        y2=f"{y100:.2f}",
        stroke=runtime_color("openjdk-c2"),
        stroke_width=1.4,
        stroke_dasharray="5,3",
    )

    group_w = plot_w / len(columns)
    bar_w = min(44.0, (group_w - 38.0) / max(1, len(runtimes)))
    bar_gap = 6.0
    total_bars_w = len(runtimes) * bar_w + (len(runtimes) - 1) * bar_gap

    for idx_c, (col_label, col_vals) in enumerate(columns):
        cx = plot_left + (idx_c + 0.5) * group_w
        start_x = cx - total_bars_w / 2.0
        for idx_rt, rt in enumerate(runtimes):
            v = col_vals.get(rt)
            if v is None:
                continue
            bx = start_x + idx_rt * (bar_w + bar_gap)
            by = y_pos(v)
            bh = max(2.0, plot_bottom - by)
            hi = is_highlight(rt)
            add_el(
                svg,
                "rect",
                x=f"{bx:.2f}",
                y=f"{by:.2f}",
                width=f"{bar_w:.2f}",
                height=f"{bh:.2f}",
                rx=3,
                fill=runtime_color(rt),
                fill_opacity=0.92 if hi else 0.80,
                stroke="#0f172a" if hi else "none",
                stroke_width=1.2 if hi else 0,
            )
            add_el(
                svg,
                "text",
                fmt_pct(v),
                x=f"{bx + bar_w / 2.0:.2f}",
                y=f"{by - 5:.1f}",
                font_size=10.5,
                font_weight="700" if hi else "500",
                fill="#0f172a" if hi else "#334155",
                text_anchor="middle",
            )
        add_el(
            svg,
            "text",
            col_label,
            x=f"{cx:.2f}",
            y=plot_bottom + 22,
            font_size=11.5,
            font_weight="600",
            fill="#0f172a",
            text_anchor="middle",
        )

    host_note = (
        f"Host: {next(iter(hosts_seen))}"
        if len(hosts_seen) == 1
        else ("Multiple hosts: " + ", ".join(sorted(hosts_seen)) if hosts_seen else "Independent suite runs")
    )
    add_el(
        svg,
        "text",
        f"{host_note} • Suites use distinct heap limits and harnesses; compare within each suite",
        x=24,
        y=height - 14,
        font_size=10.5,
        fill="#64748b",
    )
    return svg


def write_svg(svg: ET.Element, dest: Path) -> str:
    dest.parent.mkdir(parents=True, exist_ok=True)
    xml_bytes = b'<?xml version="1.0" encoding="UTF-8"?>\n' + ET.tostring(svg, encoding="utf-8") + b"\n"
    dest.write_bytes(xml_bytes)
    return hashlib.sha256(xml_bytes).hexdigest()


def render_suite_charts(data: dict, out_dir: Path, prefix: str = "") -> dict[str, str]:
    """Render SVG charts for a single DaCapo, Renaissance, or JMH JSON dataset."""
    out_dir.mkdir(parents=True, exist_ok=True)
    suite = str(data.get("suite", "app"))
    manifest: dict[str, str] = {}

    if suite == "jmh":
        fname = f"{prefix}jmh_subsystem_vs_c2.svg"
        manifest[fname] = write_svg(render_jmh_chart(data), out_dir / fname)
    else:
        norm_name = f"{prefix}{suite}_normalized_vs_c2.svg"
        manifest[norm_name] = write_svg(render_app_normalized_chart(data), out_dir / norm_name)
        rss_svg = render_app_peak_rss_chart(data)
        if rss_svg is not None:
            rss_name = f"{prefix}{suite}_memory_peak_rss.svg"
            manifest[rss_name] = write_svg(rss_svg, out_dir / rss_name)

    manifest_path = out_dir / f"{prefix}{suite}_graphs-manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return manifest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate deterministic SVG charts for DaCapo, Renaissance, JMH, and Suite Overview"
    )
    parser.add_argument("--standard", type=Path, default=None, help="Standard AWFY+SciMark2 native_results.json")
    parser.add_argument("--dacapo", type=Path, default=None, help="DaCapo aggregated JSON output")
    parser.add_argument("--renaissance", type=Path, default=None, help="Renaissance aggregated JSON output")
    parser.add_argument("--jmh", type=Path, default=None, help="JMH subsystem JSON output")
    parser.add_argument("--output", type=Path, required=True, help="Output directory for SVG charts")
    parser.add_argument("--prefix", type=str, default="")
    args = parser.parse_args(argv)

    std_data = json.loads(args.standard.read_text(encoding="utf-8")) if args.standard and args.standard.is_file() else None
    dac_data = json.loads(args.dacapo.read_text(encoding="utf-8")) if args.dacapo and args.dacapo.is_file() else None
    ren_data = json.loads(args.renaissance.read_text(encoding="utf-8")) if args.renaissance and args.renaissance.is_file() else None
    jmh_data = json.loads(args.jmh.read_text(encoding="utf-8")) if args.jmh and args.jmh.is_file() else None

    all_manifests: dict[str, str] = {}
    if dac_data:
        all_manifests.update(render_suite_charts(dac_data, args.output, prefix=args.prefix))
    if ren_data:
        all_manifests.update(render_suite_charts(ren_data, args.output, prefix=args.prefix))
    if jmh_data:
        all_manifests.update(render_suite_charts(jmh_data, args.output, prefix=args.prefix))
    if std_data or dac_data or ren_data:
        ov_name = f"{args.prefix}suite_overview.svg"
        all_manifests[ov_name] = write_svg(
            render_suite_overview_chart(
                standard_data=std_data,
                dacapo_data=dac_data,
                renaissance_data=ren_data,
            ),
            args.output / ov_name,
        )

    if not all_manifests:
        parser.error("Provide at least one of --standard, --dacapo, --renaissance, or --jmh")

    print(json.dumps(all_manifests, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
