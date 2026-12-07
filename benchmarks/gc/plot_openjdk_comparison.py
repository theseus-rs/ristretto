#!/usr/bin/env python3
"""Render publication-quality SVG comparison graphs from consolidated GC results.

Pure Python standard library (`xml.etree.ElementTree`, `json`, `math`) — zero
external plotting dependencies required. Produces deterministic vector SVGs
suitable for direct embedding in GitHub Markdown.
"""
import argparse
import hashlib
import json
import math
from pathlib import Path
import platform
import sys
import xml.etree.ElementTree as ET

# Stable display order, human labels, and colorblind-safe palette (Okabe-Ito + slate).
RUNTIME_META = {
    "ristretto-candidate-jit": ("Ristretto Immix JIT", "#0072b2", True),
    "wasm-candidate": ("Ristretto WASI (wasm32-wasip3)", "#0072b2", True),
    "ristretto-candidate": ("Ristretto Native (Interp)", "#0284c7", True),
    "g1": ("OpenJDK G1", "#e69f00", False),
    "g1-int": ("OpenJDK G1 (-Xint)", "#e69f00", False),
    "zgc": ("OpenJDK ZGC (Gen)", "#009e73", False),
    "zgc-int": ("OpenJDK ZGC (Gen, -Xint)", "#009e73", False),
    "shenandoah": ("OpenJDK Shenandoah", "#cc79a7", False),
    "shenandoah-int": ("OpenJDK Shenandoah (-Xint)", "#cc79a7", False),
    "shenandoah-gen": ("OpenJDK Shenandoah (Gen)", "#56b4e9", False),
    "shenandoah-gen-int": ("OpenJDK Shenandoah (Gen, -Xint)", "#56b4e9", False),
    "parallel": ("OpenJDK Parallel", "#d55e00", False),
    "parallel-int": ("OpenJDK Parallel (-Xint)", "#d55e00", False),
    "serial": ("OpenJDK Serial", "#7f7f7f", False),
    "serial-int": ("OpenJDK Serial (-Xint)", "#7f7f7f", False),
}

WORKLOAD_LABELS = {
    "control": "Control (scalar baseline)",
    "allocation": "Allocation (256 B byte[])",
    "roots": "Roots (16-node linked list)",
    "mixed": "Mixed (32 B–4 KiB + 1 MiB LOS)",
    "reference-array": "Reference Array (4097 Object[])",
    "multi-thread": "Multi-Thread (4 mutators, shared graph)",
    "fragmentation": "Fragmentation (~32% live set + dense arrays)",
}

WORKLOAD_SHORT = {
    "control": "control",
    "allocation": "allocation",
    "roots": "roots",
    "mixed": "mixed",
    "reference-array": "ref-array",
    "multi-thread": "multi-thread",
    "fragmentation": "fragmentation",
}

FONT_FAMILY = "system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif"


def add_el(parent, tag, text=None, **attrs):
    el = ET.SubElement(parent, tag, {k.replace("_", "-"): str(v) for k, v in attrs.items()})
    if text is not None:
        el.text = text
    return el


def runtime_label(rt):
    return RUNTIME_META.get(rt, (rt, "#444444", False))[0]


def runtime_color(rt):
    return RUNTIME_META.get(rt, (rt, "#444444", False))[1]


def is_highlight(rt):
    return RUNTIME_META.get(rt, (rt, "#444444", False))[2]


def fmt_ops(val):
    if val >= 1_000_000:
        return f"{val / 1_000_000:.2f}M"
    if val >= 1_000:
        return f"{val / 1_000:.0f}k"
    return f"{val:.0f}"


def fmt_us(val):
    if val >= 10_000:
        return f"{val / 1_000:.1f} ms"
    if val >= 1_000:
        return f"{val / 1_000:.2f} ms"
    if val >= 100:
        return f"{val:.0f} µs"
    return f"{val:.1f} µs"


def fmt_mib(val):
    return f"{val:.1f} MiB"


def nice_ticks_linear(max_val, count=5):
    if max_val <= 0:
        return [0, 1]
    raw = max_val / count
    exp = 10 ** math.floor(math.log10(raw))
    step = next(m * exp for m in (1, 2, 2.5, 5, 10) if m * exp >= raw)
    top = math.ceil(max_val / step) * step
    ticks = []
    cur = 0.0
    while cur <= top + step * 1e-6:
        ticks.append(round(cur, 6))
        cur += step
    return ticks


def nice_ticks_log(min_val, max_val):
    lo = math.floor(math.log10(max(min_val, 0.5)))
    hi = max(lo + 1, math.ceil(math.log10(max(max_val, 10.0))))
    return [10 ** e for e in range(lo, hi + 1)]


def index_groups(data):
    by_key = {}
    for g in data["groups"]:
        by_key[(g["regime"], g["workload"], g["runtime"])] = g
    return by_key


def make_canvas(width, height, title, subtitle):
    svg = ET.Element("svg", xmlns="http://www.w3.org/2000/svg", attrib={
        "width": str(width),
        "height": str(height),
        "viewBox": f"0 0 {width} {height}",
        "font-family": FONT_FAMILY,
    })
    add_el(svg, "title", title)
    add_el(svg, "rect", x=0, y=0, width=width, height=height, rx=10, fill="#ffffff", stroke="#e2e8f0", stroke_width=1)
    add_el(svg, "text", title, x=24, y=34, font_size=18, font_weight="700", fill="#0f172a")
    add_el(svg, "text", subtitle, x=24, y=54, font_size=12, fill="#475569")
    return svg


def draw_legend(svg, runtimes, x_start, y_start, max_width):
    x, y = x_start, y_start
    for rt in runtimes:
        label = runtime_label(rt)
        item_w = 22 + len(label) * 6.8 + 16
        if x + item_w > x_start + max_width and x > x_start:
            x = x_start
            y += 20
        color = runtime_color(rt)
        if is_highlight(rt):
            add_el(svg, "rect", x=x, y=y - 10, width=14, height=12, rx=2, fill=color, stroke="#0f172a", stroke_width=1.2)
            add_el(svg, "text", label, x=x + 20, y=y, font_size=11.5, font_weight="700", fill="#0f172a")
        else:
            add_el(svg, "rect", x=x, y=y - 10, width=14, height=12, rx=2, fill=color)
            add_el(svg, "text", label, x=x + 20, y=y, font_size=11.5, fill="#334155")
        x += item_w
    return y + 14


def footer_text(env):
    cpu = env.get("cpu_model", "unknown CPU")
    heap = env.get("heap_mib", "?")
    secs = env.get("seconds", "?")
    reps = env.get("repeats", "?")
    cpus = env.get("cpus", [])
    affinity_note = (
        f"Pinned CPUs {cpus}"
        if env.get("cpu_affinity_enforced", True)
        else f"Unpinned ({len(cpus)} ActiveProcessorCount)"
    )
    return (
        f"Host: {cpu} • {affinity_note} • {heap} MiB heap • "
        f"{secs}s measured / {env.get('warmup', '?')}s warmup • {reps}-run median (min–max whiskers)"
    )


def render_horizontal_bar_panels(
    data,
    regime,
    metric_key,
    title,
    subtitle,
    value_fmt,
    *,
    log_scale=False,
    higher_is_better=True,
    show_ratio_vs=None,
    workloads=None,
):
    by_key = index_groups(data)
    runtimes = data["runtimes"]
    workloads = workloads or data["workloads"]
    env = data["environment"]
    sched_rates = data.get("scheduled_rates", {})

    width = 1040
    label_col_w = 220
    plot_left = 24 + label_col_w
    plot_right = width - 165
    plot_w = plot_right - plot_left

    bar_h = 18
    bar_gap = 6
    panel_header_h = 30
    panel_footer_h = 26
    panel_body_h = len(runtimes) * (bar_h + bar_gap) - bar_gap + 12
    panel_total_h = panel_header_h + panel_body_h + panel_footer_h

    legend_y_start = 78
    # Estimate legend height by dry-running placement.
    lx, ly = 24, legend_y_start
    for rt in runtimes:
        iw = 22 + len(runtime_label(rt)) * 6.8 + 16
        if lx + iw > width - 24 and lx > 24:
            lx = 24
            ly += 20
        lx += iw
    panels_top = ly + 22
    height = panels_top + len(workloads) * (panel_total_h + 14) + 34

    svg = make_canvas(width, height, title, subtitle)
    draw_legend(svg, runtimes, 24, legend_y_start, width - 48)

    y_cursor = panels_top
    for wl in workloads:
        # Panel card
        add_el(svg, "rect", x=16, y=y_cursor, width=width - 32, height=panel_total_h,
               rx=6, fill="#f8fafc", stroke="#e2e8f0", stroke_width=1)

        wl_title = WORKLOAD_LABELS.get(wl, wl)
        if regime == "scheduled" and wl in sched_rates:
            wl_title += f"  @  {sched_rates[wl]:,} ops/s offered"
        else:
            wl_title += "  (saturation, rate = 0)"
        direction = "higher is better" if higher_is_better else "lower is better"
        scale_note = "log scale" if log_scale else "linear scale"
        add_el(svg, "text", wl_title, x=28, y=y_cursor + 20, font_size=13, font_weight="700", fill="#0f172a")
        add_el(svg, "text", f"{direction} • {scale_note}", x=width - 28, y=y_cursor + 20,
               font_size=10.5, fill="#64748b", text_anchor="end")

        rows = []
        for rt in runtimes:
            g = by_key.get((regime, wl, rt))
            if g and metric_key in g["metrics"]:
                m = g["metrics"][metric_key]
                unfinished = g["metrics"].get("unfinished", {}).get("median", 0)
                rows.append((rt, m["median"], m["min"], m["max"], unfinished))
            else:
                rows.append((rt, None, None, None, 0))

        valid_vals = [v for _, med, mn, mx, _ in rows if med is not None for v in (med, mn, mx) if v > 0]
        body_top = y_cursor + panel_header_h + 4
        body_bottom = body_top + len(runtimes) * (bar_h + bar_gap) - bar_gap

        if log_scale:
            min_v = min(valid_vals) if valid_vals else 1.0
            max_v = max(valid_vals) if valid_vals else 1000.0
            ticks = nice_ticks_log(min_v, max_v)
            lo_log = math.log10(ticks[0])
            hi_log = math.log10(ticks[-1])

            def x_pos(val):
                clamped = max(val, ticks[0])
                return plot_left + plot_w * (math.log10(clamped) - lo_log) / (hi_log - lo_log)
        else:
            max_v = max(valid_vals) if valid_vals else 1.0
            ticks = nice_ticks_linear(max_v * 1.08, count=5)
            hi_val = ticks[-1]

            def x_pos(val):
                return plot_left + plot_w * (max(val, 0.0) / hi_val)

        # Grid lines and ticks
        for t in ticks:
            tx = x_pos(t)
            add_el(svg, "line", x1=f"{tx:.2f}", x2=f"{tx:.2f}", y1=body_top - 4, y2=body_bottom + 4,
                   stroke="#cbd5e1", stroke_width=0.8, stroke_dasharray="3,3" if t != ticks[0] else "none")
            lbl = value_fmt(t) if (t > 0 or not log_scale) else "0"
            if not log_scale and t == 0:
                lbl = "0"
            add_el(svg, "text", lbl, x=f"{tx:.2f}", y=body_bottom + 18,
                   font_size=10, fill="#64748b", text_anchor="middle")

        # Bars
        for idx, (rt, med, mn, mx, unfinished) in enumerate(rows):
            by = body_top + idx * (bar_h + bar_gap)
            cy = by + bar_h / 2
            lbl_weight = "700" if is_highlight(rt) else "400"
            lbl_fill = "#0f172a" if is_highlight(rt) else "#334155"
            add_el(svg, "text", runtime_label(rt), x=plot_left - 10, y=f"{cy + 4:.1f}",
                   font_size=11.5, font_weight=lbl_weight, fill=lbl_fill, text_anchor="end")

            if med is None:
                add_el(svg, "text", "failed / n/a", x=plot_left + 6, y=f"{cy + 4:.1f}",
                       font_size=10.5, fill="#dc2626", font_style="italic")
                continue

            bar_end = x_pos(med)
            bar_w = max(2.0, bar_end - plot_left)
            color = runtime_color(rt)
            stroke = "#0f172a" if is_highlight(rt) else "none"
            sw = 1.2 if is_highlight(rt) else 0
            add_el(svg, "rect", x=f"{plot_left:.2f}", y=f"{by:.2f}", width=f"{bar_w:.2f}", height=bar_h,
                   rx=3, fill=color, fill_opacity=0.92 if is_highlight(rt) else 0.80,
                   stroke=stroke, stroke_width=sw)

            # Min-max whiskers if range is visible
            if mn is not None and mx is not None and mx > mn:
                x1, x2 = x_pos(mn), x_pos(mx)
                if x2 - x1 >= 1.5:
                    add_el(svg, "line", x1=f"{x1:.2f}", x2=f"{x2:.2f}", y1=f"{cy:.2f}", y2=f"{cy:.2f}",
                           stroke="#0f172a", stroke_width=1.4)
                    for cap_x in (x1, x2):
                        add_el(svg, "line", x1=f"{cap_x:.2f}", x2=f"{cap_x:.2f}",
                               y1=f"{cy - 4:.2f}", y2=f"{cy + 4:.2f}", stroke="#0f172a", stroke_width=1.4)

            val_text = value_fmt(med)
            if regime == "scheduled" and unfinished and unfinished > 0:
                val_text += f" ({fmt_ops(unfinished)} unfin)"
            text_x = max(bar_end, x_pos(mx) if mx is not None else bar_end) + 6
            add_el(svg, "text", val_text, x=f"{text_x:.2f}", y=f"{cy + 4:.1f}",
                   font_size=10.5, font_weight=lbl_weight, fill=lbl_fill)

        y_cursor += panel_total_h + 14

    add_el(svg, "text", footer_text(env), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return ET.tostring(svg, encoding="unicode") + "\n"


def render_tradeoff_chart(data):
    """2x2 panel scatter plot for the 4 allocating workloads: Saturation Throughput vs Scheduled Arrival p99.9."""
    by_key = index_groups(data)
    runtimes = data["runtimes"]
    env = data["environment"]
    alloc_workloads = [w for w in data["workloads"] if w != "control"]
    sched_rates = data.get("scheduled_rates", {})

    width = 980
    cols = 2
    rows_n = math.ceil(len(alloc_workloads) / cols)
    panel_w = 456
    panel_h = 270
    gap_x = 28
    gap_y = 24
    margin_x = 20

    legend_y_start = 78
    lx, ly = 24, legend_y_start
    for rt in runtimes:
        iw = 22 + len(runtime_label(rt)) * 6.8 + 16
        if lx + iw > width - 24 and lx > 24:
            lx = 24
            ly += 20
        lx += iw
    top_y = ly + 22
    height = top_y + rows_n * panel_h + (rows_n - 1) * gap_y + 42

    svg = make_canvas(
        width,
        height,
        "Throughput vs. Tail-Latency Frontier (All OpenJDK GCs vs. Ristretto)",
        "Upper-left is ideal: higher saturation throughput (right) and lower scheduled-arrival p99.9 latency (down) -> bottom-right is best!",
    )
    # Fix subtitle accurately: x = throughput (right is better), y = p99.9 latency (down is better) => bottom-right is optimal!
    svg[3].text = "Bottom-right is optimal: higher saturation throughput (x-axis) with lower scheduled-arrival p99.9 latency (y-axis, log scale)."
    draw_legend(svg, runtimes, 24, legend_y_start, width - 48)

    markers = [
        ("circle", 6.5),
        ("square", 5.5),
        ("diamond", 6.5),
        ("triangle", 6.5),
        ("inv_triangle", 6.5),
        ("circle", 5.5),
        ("square", 5.0),
    ]

    for idx, wl in enumerate(alloc_workloads):
        col = idx % cols
        row = idx // cols
        px = margin_x + col * (panel_w + gap_x)
        py = top_y + row * (panel_h + gap_y)
        add_el(svg, "rect", x=px, y=py, width=panel_w, height=panel_h,
               rx=6, fill="#f8fafc", stroke="#e2e8f0", stroke_width=1)

        title = WORKLOAD_LABELS.get(wl, wl)
        rate = sched_rates.get(wl)
        if rate:
            title += f" ({fmt_ops(rate)}/s)"
        add_el(svg, "text", title, x=px + 14, y=py + 22, font_size=12.5, font_weight="700", fill="#0f172a")

        in_left = px + 68
        in_right = px + panel_w - 22
        in_top = py + 38
        in_bottom = py + panel_h - 42
        in_w = in_right - in_left
        in_h = in_bottom - in_top

        points = []
        for rt in runtimes:
            g_sat = by_key.get(("saturation", wl, rt))
            g_sch = by_key.get(("scheduled", wl, rt))
            if g_sat and g_sch:
                tp = g_sat["metrics"].get("throughput_ops_s", {}).get("median")
                lat = g_sch["metrics"].get("response_p999_us", {}).get("median")
                if tp and lat:
                    points.append((rt, tp, lat))

        if not points:
            continue

        max_tp = max(p[1] for p in points)
        x_ticks = nice_ticks_linear(max_tp * 1.15, count=4)
        x_hi = x_ticks[-1]
        min_lat = min(p[2] for p in points)
        max_lat = max(p[2] for p in points)
        y_ticks = nice_ticks_log(min_lat * 0.7, max_lat * 1.3)
        y_lo_log, y_hi_log = math.log10(y_ticks[0]), math.log10(y_ticks[-1])

        def sx(val):
            return in_left + in_w * (val / x_hi)

        def sy(val):
            clamped = max(val, y_ticks[0])
            return in_bottom - in_h * (math.log10(clamped) - y_lo_log) / (y_hi_log - y_lo_log)

        for xt in x_ticks:
            x = sx(xt)
            add_el(svg, "line", x1=f"{x:.1f}", x2=f"{x:.1f}", y1=in_top, y2=in_bottom,
                   stroke="#e2e8f0", stroke_width=0.9)
            add_el(svg, "text", fmt_ops(xt) if xt > 0 else "0", x=f"{x:.1f}", y=in_bottom + 15,
                   font_size=9.5, fill="#64748b", text_anchor="middle")

        for yt in y_ticks:
            y = sy(yt)
            add_el(svg, "line", x1=in_left, x2=in_right, y1=f"{y:.1f}", y2=f"{y:.1f}",
                   stroke="#e2e8f0", stroke_width=0.9)
            add_el(svg, "text", fmt_us(yt), x=in_left - 8, y=f"{y + 3.5:.1f}",
                   font_size=9.5, fill="#64748b", text_anchor="end")

        # Optimal corner hint
        add_el(svg, "text", "better ->", x=in_right - 4, y=in_bottom - 6,
               font_size=9, fill="#0f766e", text_anchor="end", font_style="italic")

        # Axes labels
        add_el(svg, "text", "Saturation Throughput (ops/s)", x=in_left + in_w / 2, y=py + panel_h - 8,
               font_size=10, fill="#475569", text_anchor="middle")
        add_el(svg, "text", "Arr p99.9", x=px + 14, y=in_top + in_h / 2,
               font_size=10, fill="#475569", text_anchor="middle",
               transform=f"rotate(-90 {px + 14} {in_top + in_h / 2})")

        for r_idx, (rt, tp, lat) in enumerate(points):
            cx, cy = sx(tp), sy(lat)
            color = runtime_color(rt)
            hi = is_highlight(rt)
            stroke = "#0f172a" if hi else "#ffffff"
            sw = 2.0 if hi else 1.2
            shape, sz = markers[r_idx % len(markers)]
            if hi:
                add_el(svg, "circle", cx=f"{cx:.1f}", cy=f"{cy:.1f}", r="11",
                       fill=color, fill_opacity="0.18", stroke="none")
            if shape == "circle":
                add_el(svg, "circle", cx=f"{cx:.1f}", cy=f"{cy:.1f}", r=f"{sz:.1f}",
                       fill=color, stroke=stroke, stroke_width=sw)
            elif shape == "square":
                add_el(svg, "rect", x=f"{cx - sz:.1f}", y=f"{cy - sz:.1f}",
                       width=f"{2 * sz:.1f}", height=f"{2 * sz:.1f}",
                       fill=color, stroke=stroke, stroke_width=sw)
            elif shape == "diamond":
                pts = f"{cx:.1f},{cy - sz:.1f} {cx + sz:.1f},{cy:.1f} {cx:.1f},{cy + sz:.1f} {cx - sz:.1f},{cy:.1f}"
                add_el(svg, "polygon", points=pts, fill=color, stroke=stroke, stroke_width=sw)
            elif shape == "triangle":
                pts = f"{cx:.1f},{cy - sz:.1f} {cx + sz:.1f},{cy + sz:.1f} {cx - sz:.1f},{cy + sz:.1f}"
                add_el(svg, "polygon", points=pts, fill=color, stroke=stroke, stroke_width=sw)
            else:
                pts = f"{cx - sz:.1f},{cy - sz:.1f} {cx + sz:.1f},{cy - sz:.1f} {cx:.1f},{cy + sz:.1f}"
                add_el(svg, "polygon", points=pts, fill=color, stroke=stroke, stroke_width=sw)

            if hi:
                anchor = "end" if cx > in_left + in_w * 0.7 else "start"
                dx = -12 if anchor == "end" else 12
                short_tag = (
                    "Ristretto WASI" if rt == "wasm-candidate"
                    else "Ristretto Interp" if rt == "ristretto-candidate"
                    else "Ristretto"
                )
                add_el(svg, "text", short_tag, x=f"{cx + dx:.1f}", y=f"{cy - 6:.1f}",
                       font_size=10, font_weight="700", fill="#0f172a", text_anchor=anchor)

    add_el(svg, "text", footer_text(env), x=24, y=height - 14, font_size=10.5, fill="#64748b")
    return ET.tostring(svg, encoding="unicode") + "\n"


def generate_all(results_path, output_dir, prefix=""):
    data = json.loads(results_path.read_text())
    output_dir.mkdir(parents=True, exist_ok=True)
    written = {}
    is_wasi = prefix.startswith("wasi") or data.get("environment", {}).get("mode") == "wasi"
    tier_title = "WASM/WASI & Interpreter" if is_wasi else "Native JIT"

    charts = [
        (
            f"{prefix}throughput_saturation.svg",
            render_horizontal_bar_panels(
                data,
                "saturation",
                "throughput_ops_s",
                f"Saturation Throughput ({tier_title}): Ristretto vs. All OpenJDK 25 GCs",
                "Completed operations/second under closed-loop saturation (rate = 0). Identical Java 8 bytecode & 64 MiB heap.",
                fmt_ops,
                log_scale=False,
                higher_is_better=True,
            ),
        ),
        (
            f"{prefix}latency_p999_scheduled.svg",
            render_horizontal_bar_panels(
                data,
                "scheduled",
                "response_p999_us",
                f"Scheduled-Arrival p99.9 Latency ({tier_title}): Ristretto vs. All OpenJDK 25 GCs",
                "Arrival-to-completion p99.9 latency (microseconds, log scale) under fixed offered rates.",
                fmt_us,
                log_scale=True,
                higher_is_better=False,
            ),
        ),
        (
            f"{prefix}latency_p9999_scheduled.svg",
            render_horizontal_bar_panels(
                data,
                "scheduled",
                "response_p9999_us",
                f"Scheduled-Arrival p99.99 Latency ({tier_title}): Ristretto vs. All OpenJDK 25 GCs",
                "Arrival-to-completion p99.99 latency (microseconds, log scale) under fixed offered rates.",
                fmt_us,
                log_scale=True,
                higher_is_better=False,
            ),
        ),
        (
            f"{prefix}memory_peak_rss.svg",
            render_horizontal_bar_panels(
                data,
                "saturation",
                "process_peak_rss_mib",
                f"Whole-Process Peak RSS ({tier_title}): Ristretto vs. All OpenJDK 25 GCs",
                "Peak resident set size (MiB, includes VM/Wasmtime, class metadata, and 64 MiB managed heap) during saturation.",
                fmt_mib,
                log_scale=False,
                higher_is_better=False,
            ),
        ),
        (
            f"{prefix}throughput_vs_latency_tradeoff.svg",
            render_tradeoff_chart(data),
        ),
    ]

    for filename, svg_content in charts:
        dest = output_dir / filename
        dest.write_text(svg_content, encoding="utf-8")
        written[filename] = hashlib.sha256(dest.read_bytes()).hexdigest()

    manifest_name = f"{prefix}graphs-manifest.json"
    manifest = {
        "generator": str(Path(__file__).name),
        "python": platform.python_version(),
        "input_sha256": hashlib.sha256(results_path.read_bytes()).hexdigest(),
        "graphs_sha256": written,
    }
    (output_dir / manifest_name).write_text(json.dumps(manifest, indent=2) + "\n")
    return list(written.keys())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path, help="Consolidated results.json produced by run_openjdk_comparison.py")
    parser.add_argument("--output", type=Path, required=True, help="Output directory for generated SVG graphs")
    parser.add_argument("--prefix", default="", help="Optional filename prefix (e.g. 'wasi_')")
    args = parser.parse_args()
    names = generate_all(args.results, args.output, prefix=args.prefix)
    print(f"Generated {len(names)} SVG graphs in {args.output}: {', '.join(names)}")


if __name__ == "__main__":
    main()
