#!/usr/bin/env python3
"""Render publication-quality SVG comparison graphs from AWFY + SciMark2 results.

Pure Python 3.11+ standard library (`xml.etree.ElementTree`, `json`, `math`) — zero
external plotting dependencies required. Mirrors `benchmarks/gc/plot_openjdk_comparison.py`
aesthetics (Okabe-Ito colorblind-safe palette, deterministic vector SVGs).
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
from pathlib import Path
import xml.etree.ElementTree as ET

RUNTIME_META: dict[str, tuple[str, str, bool]] = {
    "ristretto-jit": ("Ristretto Immix JIT", "#0072b2", True),
    "ristretto-wasi-jit": ("Ristretto Wasm JIT (wasm32-wasip3)", "#56b4e9", True),
    "openjdk-c2": ("OpenJDK 25 C2 (Default)", "#e69f00", False),
    "openjdk-c1": ("OpenJDK 25 C1 (Tier 1)", "#009e73", False),
    "ristretto-wasi": ("Ristretto WASI (wasm32-wasip3)", "#0072b2", True),
    "ristretto-int": ("Ristretto Native (Interp)", "#0284c7", True),
    "openjdk-int": ("OpenJDK 25 (-Xint)", "#7f7f7f", False),
}

CATEGORY_LABELS: dict[str, str] = {
    "awfy-micro": "AWFY Micro (9)",
    "awfy-macro": "AWFY Macro (5)",
    "scimark2": "SciMark 2.0 Numeric (5)",
    "overall": "Overall Geomean (19)",
}

WARMUP_REPRESENTATIVES = (
    "Mandelbrot",
    "NBody",
    "Storage",
    "DeltaBlue",
    "Havlak",
    "Richards",
    "SciMark_FFT",
    "SciMark_LU",
)

FONT_FAMILY = "system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif"


def add_el(parent: ET.Element, tag: str, text: str | None = None, **attrs: object) -> ET.Element:
    el = ET.SubElement(parent, tag, {k.replace("_", "-"): str(v) for k, v in attrs.items()})
    if text is not None:
        el.text = text
    return el


def runtime_label(rt: str) -> str:
    return RUNTIME_META.get(rt, (rt, "#444444", False))[0]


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


def fmt_ms(val_us: float) -> str:
    ms = val_us / 1000.0
    if ms >= 100.0:
        return f"{ms:.0f} ms"
    if ms >= 10.0:
        return f"{ms:.1f} ms"
    if ms >= 1.0:
        return f"{ms:.2f} ms"
    return f"{val_us:.0f} µs"


def fmt_mib(val: float) -> str:
    return f"{val:.1f} MiB"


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


def nice_ticks_log(min_val: float, max_val: float) -> list[float]:
    lo = math.floor(math.log10(max(min_val, 1e-3)))
    hi = max(lo + 1, math.ceil(math.log10(max(max_val, 1.0))))
    return [10.0 ** e for e in range(lo, hi + 1)]


def index_groups(data: dict) -> dict[tuple[str, str], dict]:
    return {(g["benchmark"], g["runtime"]): g for g in data["groups"]}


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


def draw_legend(svg: ET.Element, runtimes: list[str], x_start: float, y_start: float, max_width: float) -> float:
    x, y = x_start, y_start
    for rt in runtimes:
        label = runtime_label(rt)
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


def footer_text(env: dict) -> str:
    cpu = env.get("cpu", "unknown CPU")
    os_name = env.get("os", "")
    heap = env.get("heap_mib", "?")
    wu = env.get("warmup_iters", "?")
    ms = env.get("measured_iters", "?")
    reps = env.get("repeats", "?")
    return (
        f"Host: {cpu} ({os_name}) • {heap} MiB heap • "
        f"{wu} warmup + {ms} measured iters × {reps} forks (median)"
    )


def render_normalized_chart(data: dict) -> ET.Element:
    """Horizontal bar chart of % of baseline across all benchmarks + Overall Geomean."""
    mode = data["mode"]
    baseline_rt = data["baseline_runtime"]
    by_key = index_groups(data)
    env = data["environment"]
    benchmarks = data["benchmarks"]

    if mode == "native":
        plot_runtimes = [rt for rt in data["runtimes"] if rt != baseline_rt]
        title = "Standard Benchmark Performance vs. OpenJDK 25 C2 (% of OpenJDK C2)"
        subtitle = "AWFY (14) + SciMark 2.0 (5) steady-state speed relative to OpenJDK 25 C2 = 100% (higher is better)"
    else:
        plot_runtimes = [rt for rt in data["runtimes"] if rt != baseline_rt]
        title = "WASI & Interpreter Performance vs. OpenJDK 25 -Xint (% of OpenJDK -Xint)"
        subtitle = "AWFY (14) + SciMark 2.0 (5) steady-state speed relative to OpenJDK 25 -Xint = 100% (higher is better)"

    # Group benchmarks by category + overall summary row at the bottom.
    cat_order = ("awfy-micro", "awfy-macro", "scimark2")
    sections: list[tuple[str, list[tuple[str, dict[str, float | None]]]]] = []
    for cat in cat_order:
        items: list[tuple[str, dict[str, float | None]]] = []
        for b in benchmarks:
            if b["category"] != cat:
                continue
            vals = {}
            for rt in plot_runtimes:
                g = by_key.get((b["name"], rt))
                vals[rt] = float(g["pct_of_baseline"]) if (g and g.get("pct_of_baseline") is not None) else None
            items.append((b["name"], vals))
        if items:
            sections.append((CATEGORY_LABELS[cat], items))

    # Add Overall Geomean section.
    gm_vals = {}
    for rt in plot_runtimes:
        s = data["summary_by_runtime"].get(rt, {})
        gm_vals[rt] = float(s["overall_geomean_pct"]) if s.get("overall_geomean_pct") is not None else None
    sections.append(("Overall Geometric Mean", [("Overall Geomean", gm_vals)]))

    all_vals = [
        v
        for _, items in sections
        for _, vals in items
        for v in vals.values()
        if v is not None
    ]
    max_pct = max([105.0, *(all_vals or [100.0])])
    ticks = nice_ticks_linear(max_pct * 1.08, count=6)
    hi_val = max(ticks[-1], 100.0)

    width = 1080
    label_col_w = 185
    plot_left = 24 + label_col_w
    plot_right = width - 120
    plot_w = plot_right - plot_left

    bar_h = 13
    bar_gap = 3
    row_pad = 7
    row_h = len(plot_runtimes) * (bar_h + bar_gap) - bar_gap + row_pad
    sec_header_h = 26
    sec_gap = 14

    legend_y = 78
    legend_end = 98
    body_top_start = legend_end + 18

    total_body_h = 0
    for _, items in sections:
        total_body_h += sec_header_h + len(items) * row_h + 10 + sec_gap
    height = int(body_top_start + total_body_h + 52)

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, [*plot_runtimes, baseline_rt], 24, legend_y, width - 48)

    def x_pos(val: float) -> float:
        return plot_left + plot_w * (max(0.0, min(val, hi_val)) / hi_val)

    y_cur = body_top_start
    for sec_title, items in sections:
        panel_h = sec_header_h + len(items) * row_h + 8
        is_overall = sec_title.startswith("Overall")
        add_el(
            svg,
            "rect",
            x=16,
            y=y_cur,
            width=width - 32,
            height=panel_h,
            rx=6,
            fill="#eff6ff" if is_overall else "#f8fafc",
            stroke="#93c5fd" if is_overall else "#e2e8f0",
            stroke_width=1.2 if is_overall else 1,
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

        # Reference line: 100% OpenJDK baseline.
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
        for bname, vals in items:
            mid_y = row_y + (len(plot_runtimes) * (bar_h + bar_gap) - bar_gap) / 2.0
            add_el(
                svg,
                "text",
                bname,
                x=plot_left - 10,
                y=f"{mid_y + 4:.1f}",
                font_size=11.5,
                font_weight="700" if is_overall else "500",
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

    # Shared bottom X-axis labels + baseline callout.
    axis_y = y_cur - sec_gap + 14
    for t in ticks:
        tx = x_pos(t)
        add_el(svg, "text", f"{t:.0f}%", x=f"{tx:.2f}", y=axis_y, font_size=10.5, fill="#475569", text_anchor="middle")
    add_el(
        svg,
        "text",
        f"100% ({runtime_label(baseline_rt)})",
        x=f"{x_pos(100.0):.2f}",
        y=body_top_start - 5,
        font_size=10,
        font_weight="700",
        fill=runtime_color(baseline_rt),
        text_anchor="middle",
    )

    add_el(svg, "text", footer_text(env), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def render_category_geomean_chart(data: dict) -> ET.Element:
    """Grouped vertical bar chart of Category & Overall Geometric Means (% of baseline)."""
    mode = data["mode"]
    baseline_rt = data["baseline_runtime"]
    runtimes = list(data["runtimes"])
    env = data["environment"]

    cats = ("awfy-micro", "awfy-macro", "scimark2", "overall")
    if mode == "native":
        title = "Suite & Category Geometric Mean (% of OpenJDK 25 C2)"
        subtitle = "Geometric mean steady-state speed per benchmark category relative to OpenJDK 25 C2 = 100% (higher is better)"
    else:
        title = "WASI & Interpreter Category Geometric Mean (% of OpenJDK 25 -Xint)"
        subtitle = "Geometric mean steady-state speed per benchmark category relative to OpenJDK 25 -Xint = 100%"

    width = 960
    height = 460
    plot_left = 74
    plot_right = width - 36
    plot_top = 118
    plot_bottom = height - 74
    plot_w = plot_right - plot_left
    plot_h = plot_bottom - plot_top

    vals_all = [100.0]
    for rt in runtimes:
        s = data["summary_by_runtime"].get(rt, {})
        for c in cats:
            v = s.get("overall_geomean_pct") if c == "overall" else s.get("category_geomean_pct", {}).get(c)
            if isinstance(v, (int, float)):
                vals_all.append(float(v))

    ticks = nice_ticks_linear(max(vals_all) * 1.12, count=5)
    hi_val = max(ticks[-1], 100.0)

    def y_pos(val: float) -> float:
        return plot_bottom - plot_h * (max(0.0, val) / hi_val)

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, runtimes, 24, 78, width - 48)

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
        add_el(svg, "text", f"{t:.0f}%", x=plot_left - 10, y=f"{ty + 4:.1f}", font_size=10.5, fill="#475569", text_anchor="end")

    group_w = plot_w / len(cats)
    bar_w = min(46.0, (group_w - 42.0) / max(1, len(runtimes)))
    bar_gap = 6.0
    total_bars_w = len(runtimes) * bar_w + (len(runtimes) - 1) * bar_gap

    for idx_c, c in enumerate(cats):
        cx = plot_left + (idx_c + 0.5) * group_w
        start_x = cx - total_bars_w / 2.0
        for idx_rt, rt in enumerate(runtimes):
            s = data["summary_by_runtime"].get(rt, {})
            v = s.get("overall_geomean_pct") if c == "overall" else s.get("category_geomean_pct", {}).get(c)
            if not isinstance(v, (int, float)):
                continue
            bx = start_x + idx_rt * (bar_w + bar_gap)
            by = y_pos(float(v))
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
                fmt_pct(float(v)),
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
            CATEGORY_LABELS[c],
            x=f"{cx:.2f}",
            y=plot_bottom + 22,
            font_size=11.5,
            font_weight="700" if c == "overall" else "500",
            fill="#0f172a",
            text_anchor="middle",
        )

    add_el(svg, "text", footer_text(env), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def render_warmup_curves_chart(data: dict) -> ET.Element:
    """2x4 multi-panel iteration-by-iteration warmup curves (log Y ms)."""
    by_key = index_groups(data)
    runtimes = list(data["runtimes"])
    env = data["environment"]
    wu_iters = int(env.get("warmup_iters", 10))
    avail = [b["name"] for b in data["benchmarks"]]
    panels = [b for b in WARMUP_REPRESENTATIVES if b in avail]
    if len(panels) < 8:
        for b in avail:
            if b not in panels:
                panels.append(b)
            if len(panels) == 8:
                break

    cols = 4 if len(panels) > 4 else max(1, len(panels))
    rows = math.ceil(len(panels) / cols)
    width = 1120
    panel_w = (width - 48 - (cols - 1) * 16) / cols
    panel_h = 205
    top_y = 108
    height = int(top_y + rows * (panel_h + 18) + 36)

    svg = make_canvas(
        width,
        height,
        "Warmup Curves: Iteration 1 to Steady State (ms, log scale — lower is better)",
        "Per-iteration median across forks; shaded region marks warmup iterations before steady-state measurement",
    )
    draw_legend(svg, runtimes, 24, 78, width - 48)

    for idx_p, bname in enumerate(panels):
        r = idx_p // cols
        c = idx_p % cols
        px = 24 + c * (panel_w + 16)
        py = top_y + r * (panel_h + 18)

        add_el(
            svg,
            "rect",
            x=f"{px:.1f}",
            y=f"{py:.1f}",
            width=f"{panel_w:.1f}",
            height=panel_h,
            rx=6,
            fill="#f8fafc",
            stroke="#e2e8f0",
            stroke_width=1,
        )
        add_el(svg, "text", bname, x=f"{px + 10:.1f}", y=f"{py + 18:.1f}", font_size=12, font_weight="700", fill="#0f172a")

        in_left = px + 46
        in_right = px + panel_w - 12
        in_top = py + 28
        in_bottom = py + panel_h - 26
        in_w = in_right - in_left
        in_h = in_bottom - in_top

        curves: list[tuple[str, list[float]]] = []
        all_ms: list[float] = []
        max_len = 1
        for rt in runtimes:
            g = by_key.get((bname, rt))
            if g and g.get("curve_median_us"):
                ms_list = [max(0.001, float(v) / 1000.0) for v in g["curve_median_us"]]
                curves.append((rt, ms_list))
                all_ms.extend(ms_list)
                max_len = max(max_len, len(ms_list))

        if not all_ms:
            continue

        ticks = nice_ticks_log(min(all_ms), max(all_ms))
        lo_log = math.log10(ticks[0])
        hi_log = math.log10(ticks[-1])

        def x_iter(i: int) -> float:
            if max_len <= 1:
                return in_left
            return in_left + in_w * (i / (max_len - 1))

        def y_ms(val: float) -> float:
            clamped = max(val, ticks[0])
            return in_bottom - in_h * ((math.log10(clamped) - lo_log) / (hi_log - lo_log))

        # Shade warmup region.
        if wu_iters > 0 and max_len > 1:
            wu_x = x_iter(min(wu_iters, max_len - 1))
            add_el(
                svg,
                "rect",
                x=f"{in_left:.1f}",
                y=f"{in_top:.1f}",
                width=f"{max(0.0, wu_x - in_left):.1f}",
                height=f"{in_h:.1f}",
                fill="#e2e8f0",
                fill_opacity=0.45,
            )

        for t in ticks:
            ty = y_ms(t)
            add_el(
                svg,
                "line",
                x1=f"{in_left:.1f}",
                x2=f"{in_right:.1f}",
                y1=f"{ty:.1f}",
                y2=f"{ty:.1f}",
                stroke="#cbd5e1",
                stroke_width=0.7,
                stroke_dasharray="2,2",
            )
            lbl = f"{t:g}" if t >= 1 else f"{t:.2g}"
            add_el(svg, "text", lbl, x=f"{in_left - 5:.1f}", y=f"{ty + 3.5:.1f}", font_size=9, fill="#64748b", text_anchor="end")

        # X axis labels: 1, warmup, end.
        for x_i in sorted({0, min(wu_iters, max_len - 1), max_len - 1}):
            add_el(
                svg,
                "text",
                str(x_i + 1),
                x=f"{x_iter(x_i):.1f}",
                y=f"{in_bottom + 14:.1f}",
                font_size=9,
                fill="#64748b",
                text_anchor="middle",
            )

        # Draw curves (highlight last so Ristretto stays on top).
        for rt, ms_list in sorted(curves, key=lambda item: is_highlight(item[0])):
            pts = " ".join(f"{x_iter(i):.1f},{y_ms(v):.1f}" for i, v in enumerate(ms_list))
            hi = is_highlight(rt)
            add_el(
                svg,
                "polyline",
                points=pts,
                fill="none",
                stroke=runtime_color(rt),
                stroke_width=2.3 if hi else 1.7,
                stroke_linejoin="round",
                stroke_linecap="round",
            )

    add_el(svg, "text", footer_text(env), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def render_peak_rss_chart(data: dict) -> ET.Element:
    """Whole-process Peak RSS (MiB) grouped horizontal bar chart."""
    by_key = index_groups(data)
    runtimes = list(data["runtimes"])
    env = data["environment"]
    benchmarks = data["benchmarks"]
    mode = data["mode"]

    title = (
        "Whole-Process Peak RSS Memory — Native JIT Comparison (MiB, lower is better)"
        if mode == "native"
        else "Whole-Process Peak RSS Memory — WASI & Interpreter Comparison (MiB, lower is better)"
    )
    subtitle = f"Includes VM binary, JIT/interpreter metadata, and {env.get('heap_mib', '?')} MiB managed heap limit"

    rows_data: list[tuple[str, dict[str, float | None], bool]] = []
    for b in benchmarks:
        vals = {}
        for rt in runtimes:
            g = by_key.get((b["name"], rt))
            vals[rt] = float(g["peak_rss_mib"]) if (g and g.get("peak_rss_mib") is not None) else None
        rows_data.append((b["name"], vals, False))

    med_vals = {}
    for rt in runtimes:
        s = data["summary_by_runtime"].get(rt, {})
        med_vals[rt] = float(s["median_peak_rss_mib"]) if s.get("median_peak_rss_mib") is not None else None
    rows_data.append(("Suite Median RSS", med_vals, True))

    all_vals = [v for _, vals, _ in rows_data for v in vals.values() if v is not None]
    ticks = nice_ticks_linear((max(all_vals) if all_vals else 100.0) * 1.12, count=6)
    hi_val = ticks[-1]

    width = 1060
    label_col_w = 185
    plot_left = 24 + label_col_w
    plot_right = width - 95
    plot_w = plot_right - plot_left

    bar_h = 9
    bar_gap = 2
    row_pad = 8
    row_h = len(runtimes) * (bar_h + bar_gap) - bar_gap + row_pad
    body_top = 114
    body_h = len(rows_data) * row_h + 12
    height = int(body_top + body_h + 52)

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, runtimes, 24, 78, width - 48)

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
            add_el(
                svg,
                "line",
                x1=24,
                x2=width - 24,
                y1=y_cur - 4,
                y2=y_cur - 4,
                stroke="#94a3b8",
                stroke_width=1,
            )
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
                font_size=8.8,
                font_weight="700" if hi else "400",
                fill="#0f172a" if hi else "#475569",
            )
        y_cur += row_h

    add_el(svg, "text", footer_text(env), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return svg


def write_svg(svg: ET.Element, dest: Path) -> str:
    dest.parent.mkdir(parents=True, exist_ok=True)
    xml_bytes = b'<?xml version="1.0" encoding="UTF-8"?>\n' + ET.tostring(svg, encoding="utf-8") + b"\n"
    dest.write_bytes(xml_bytes)
    return hashlib.sha256(xml_bytes).hexdigest()


def render_all(data: dict, out_dir: Path, prefix: str = "") -> dict[str, str]:
    out_dir.mkdir(parents=True, exist_ok=True)
    mode = data["mode"]
    manifest: dict[str, str] = {}

    if mode == "native":
        charts = {
            f"{prefix}normalized_vs_c2.svg": render_normalized_chart(data),
            f"{prefix}category_geomean.svg": render_category_geomean_chart(data),
            f"{prefix}warmup_curves.svg": render_warmup_curves_chart(data),
            f"{prefix}memory_peak_rss.svg": render_peak_rss_chart(data),
        }
    else:
        charts = {
            f"{prefix}normalized_vs_xint.svg": render_normalized_chart(data),
            f"{prefix}category_geomean.svg": render_category_geomean_chart(data),
            f"{prefix}memory_peak_rss.svg": render_peak_rss_chart(data),
        }

    for filename, svg in charts.items():
        manifest[filename] = write_svg(svg, out_dir / filename)

    manifest_path = out_dir / f"{prefix}graphs-manifest.json"
    manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate SVG charts from standard benchmark JSON")
    parser.add_argument("results_json", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--prefix", type=str, default="")
    args = parser.parse_args()

    data = json.loads(args.results_json.read_text(encoding="utf-8"))
    manifest = render_all(data, args.output, prefix=args.prefix)
    print(json.dumps(manifest, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
