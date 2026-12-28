#!/usr/bin/env python3
"""Cold startup & time-to-first-iteration benchmark suite comparing Ristretto vs OpenJDK 25."""

from __future__ import annotations

import argparse
import datetime
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
STARTUP_SRC = HERE / "startup"
STARTUP_CLASSES = HERE / "build" / "startup_classes"

BENCHMARKS = [
    ("HelloWorld", "Hello, Ristretto!", "Minimal cold JVM boot + System.out.println"),
    ("ClassLoadBurst", "ClassLoadBurst=", "Cold loading of ~120 java.base classes with sparse method invocation"),
    ("StartupToFirstIter", "StartupToFirstIter ", "Cold JVM boot + first iteration (sieve, HashMap, StringBuilder, sort)"),
]

COLORS = {
    "openjdk-c2": "#2563EB",
    "openjdk-c1": "#0891B2",
    "openjdk-int": "#64748B",
    "ristretto-jit": "#EA580C",
    "ristretto-jit-cds": "#16A34A",
    "ristretto-int": "#D97706",
    "ristretto-int-cds": "#059669",
    "ristretto-wasi": "#7C3AED",
    "ristretto-wasi-aot": "#9333EA",
}

LABELS = {
    "openjdk-c2": "OpenJDK 25 (default)",
    "openjdk-c1": "OpenJDK 25 (C1)",
    "openjdk-int": "OpenJDK 25 (-Xint)",
    "ristretto-jit": "Ristretto (JIT)",
    "ristretto-jit-cds": "Ristretto (JIT + CDS)",
    "ristretto-int": "Ristretto (-Xint)",
    "ristretto-int-cds": "Ristretto (-Xint + CDS)",
    "ristretto-wasi": "Ristretto (WASI)",
    "ristretto-wasi-aot": "Ristretto (WASI AOT + CDS)",
}


def exe_name(base: str) -> str:
    return f"{base}.exe" if os.name == "nt" else base


def compile_startup_benchmarks(jdk: Path) -> Path:
    javac = jdk / "bin" / exe_name("javac")
    STARTUP_CLASSES.mkdir(parents=True, exist_ok=True)
    sources = [str(STARTUP_SRC / f"{name}.java") for name, _, _ in BENCHMARKS]
    is_jdk8 = not (jdk / "lib" / "modules").is_file()
    release_flags = ["-source", "8", "-target", "8"] if is_jdk8 else ["--release", "8"]
    subprocess.run(
        [str(javac), *release_flags, "-d", str(STARTUP_CLASSES), *sources],
        check=True,
    )
    return STARTUP_CLASSES


def build_cmd(
    runtime: str,
    main_class: str,
    jdk: Path,
    classes: Path,
    heap_mib: int,
    workers: int,
    ristretto: Path,
    wasm: Path | None,
    cwasm: Path | None,
    wasmtime: Path | None,
    wasm_jdk: Path | None,
    cds_archive: Path | None,
    wasi_cds_archive: Path | None,
) -> tuple[list[str], dict[str, str] | None]:
    java = jdk / "bin" / exe_name("java")
    if runtime == "openjdk-c2":
        return [str(java), f"-Xmx{heap_mib}m", "-cp", str(classes), main_class], None
    if runtime == "openjdk-c1":
        return [str(java), "-XX:TieredStopAtLevel=1", f"-Xmx{heap_mib}m", "-cp", str(classes), main_class], None
    if runtime == "openjdk-int":
        return [str(java), "-Xint", f"-Xmx{heap_mib}m", "-cp", str(classes), main_class], None
    if runtime == "ristretto-jit":
        return [str(ristretto), str(jdk), str(classes), str(heap_mib), str(workers), "jit", main_class], None
    if runtime == "ristretto-jit-cds":
        assert cds_archive is not None
        env = dict(os.environ)
        env["RISTRETTO_CDS_ARCHIVE"] = str(cds_archive)
        return [str(ristretto), str(jdk), str(classes), str(heap_mib), str(workers), "jit", main_class], env
    if runtime == "ristretto-int":
        return [str(ristretto), str(jdk), str(classes), str(heap_mib), str(workers), "int", main_class], None
    if runtime == "ristretto-int-cds":
        assert cds_archive is not None
        env = dict(os.environ)
        env["RISTRETTO_CDS_ARCHIVE"] = str(cds_archive)
        return [str(ristretto), str(jdk), str(classes), str(heap_mib), str(workers), "int", main_class], env
    if runtime == "ristretto-wasi":
        assert wasm is not None and wasmtime is not None
        guest_jdk = wasm_jdk or jdk
        return [
            str(wasmtime),
            "run",
            "-W", "max-wasm-stack=8388608",
            "-W", "component-model-async",
            "-S", "p3",
            "-S", "http",
            "--dir", f"{guest_jdk}::/jdk",
            "--dir", f"{classes}::/classes",
            str(wasm),
            "/jdk", "/classes", str(heap_mib), "0", "int", main_class,
        ], None
    if runtime == "ristretto-wasi-aot":
        assert cwasm is not None and wasmtime is not None
        guest_jdk = wasm_jdk or jdk
        cmd = [
            str(wasmtime),
            "run",
            "--allow-precompiled",
            "-W", "max-wasm-stack=8388608",
            "-W", "component-model-async",
            "-S", "p3",
            "-S", "http",
            "--dir", f"{guest_jdk}::/jdk",
            "--dir", f"{classes}::/classes",
        ]
        if wasi_cds_archive is not None and wasi_cds_archive.is_file():
            cmd.extend([
                "--dir", f"{wasi_cds_archive.parent}::/cds",
                "--env", f"RISTRETTO_CDS_ARCHIVE=/cds/{wasi_cds_archive.name}",
            ])
        cmd.extend([
            str(cwasm),
            "/jdk", "/classes", str(heap_mib), "0", "int", main_class,
        ])
        return cmd, None
    raise ValueError(f"unknown runtime: {runtime}")


def measure_one(
    cmd: list[str],
    expected_substr: str,
    timeout: int,
    env: dict[str, str] | None = None,
) -> float:
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, env=env)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    if proc.returncode != 0:
        raise RuntimeError(f"command failed rc={proc.returncode}: {proc.stderr[:400]}")
    if expected_substr not in proc.stdout:
        raise RuntimeError(f"missing '{expected_substr}' in stdout: {proc.stdout[:200]}")
    return elapsed_ms


def render_svg(data: dict, out_path: Path) -> None:
    runtimes = data["runtimes"]
    benches = [b["name"] for b in data["benchmarks"]]
    groups = data["groups"]

    width = 980
    left_pad = 190
    right_pad = 90
    legend_rows = 2 if len(runtimes) > 5 else 1
    top_pad = 92 + (legend_rows - 1) * 20
    row_h = 22
    bench_gap = 24
    chart_w = width - left_pad - right_pad

    max_ms = max(
        (groups[b][rt]["median_ms"] for b in benches for rt in runtimes if rt in groups[b]),
        default=100.0,
    )
    max_ms = max(max_ms * 1.15, 10.0)

    total_rows = len(benches) * len(runtimes)
    height = top_pad + total_rows * row_h + len(benches) * bench_gap + 60

    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">',
        '<rect width="100%" height="100%" fill="#FFFFFF"/>',
        '<style>'
        'text{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;fill:#0F172A}'
        '.title{font-size:18px;font-weight:700}'
        '.sub{font-size:12px;fill:#475569}'
        '.bname{font-size:13px;font-weight:600}'
        '.val{font-size:11px;font-weight:600;fill:#334155}'
        '.axis{font-size:11px;fill:#64748B}'
        '.leg{font-size:11px;fill:#334155}'
        '</style>',
        '<text x="24" y="34" class="title">Cold JVM Startup &amp; First-Iteration Latency (Lower is Better)</text>',
        f'<text x="24" y="54" class="sub">Median wall-clock ms across {data["repeats"]} cold process launches per runtime (OpenJDK 25 vs Ristretto + CDS / WASI AOT)</text>',
    ]

    # Wrapped legend
    lx = 24
    ly = 74
    for rt in runtimes:
        col = COLORS.get(rt, "#334155")
        lbl = LABELS.get(rt, rt)
        item_w = max(135, len(lbl) * 6 + 34)
        if lx + item_w > width - 24:
            lx = 24
            ly += 20
        parts.append(f'<rect x="{lx}" y="{ly - 9}" width="11" height="11" rx="2" fill="{col}"/>')
        parts.append(f'<text x="{lx + 16}" y="{ly}" class="leg">{lbl}</text>')
        lx += item_w

    # Vertical grid ticks
    for i in range(6):
        v = max_ms * i / 5.0
        x = left_pad + chart_w * i / 5.0
        parts.append(f'<line x1="{x:.1f}" y1="{top_pad - 6}" x2="{x:.1f}" y2="{height - 36}" stroke="#E2E8F0" stroke-width="1"/>')
        parts.append(f'<text x="{x:.1f}" y="{height - 18}" text-anchor="middle" class="axis">{v:.0f} ms</text>')

    y = top_pad
    for b in benches:
        mid_y = y + (len(runtimes) * row_h) / 2.0 + 4
        parts.append(f'<text x="{left_pad - 14}" y="{mid_y:.1f}" text-anchor="end" class="bname">{b}</text>')
        for rt in runtimes:
            rec = groups[b][rt]
            ms = rec["median_ms"]
            bw = max(2.0, (ms / max_ms) * chart_w)
            col = COLORS.get(rt, "#334155")
            parts.append(f'<rect x="{left_pad}" y="{y + 3}" width="{bw:.1f}" height="{row_h - 6}" rx="3" fill="{col}"/>')
            parts.append(f'<text x="{left_pad + bw + 6:.1f}" y="{y + row_h - 7}" class="val">{ms:.1f} ms</text>')
            y += row_h
        y += bench_gap

    parts.append("</svg>")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text("\n".join(parts) + "\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Run cold JVM startup benchmarks")
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--wasm-jdk", type=Path, default=None)
    parser.add_argument("--ristretto", type=Path, default=ROOT / "target" / "release" / "examples" / exe_name("standard_bench"))
    parser.add_argument("--wasm", type=Path, default=ROOT / "target" / "wasm32-wasip3" / "release" / "examples" / "standard_bench.wasm")
    parser.add_argument("--wasmtime", type=Path, default=None)
    parser.add_argument("--heap-mib", type=int, default=256)
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--out-json", type=Path, default=HERE / "results" / "startup_results.json")
    parser.add_argument("--out-svg", type=Path, default=HERE / "results" / "graphs" / "startup_comparison.svg")
    args = parser.parse_args()

    jdk = args.jdk.resolve()
    classes = compile_startup_benchmarks(jdk)
    cds_dir = HERE / "build" / "startup_cds"
    cds_dir.mkdir(parents=True, exist_ok=True)

    has_jimage_cds = (jdk / "lib" / "modules").is_file()
    runtimes = [
        "openjdk-c2",
        "openjdk-c1",
        "openjdk-int",
        "ristretto-jit",
        *(["ristretto-jit-cds"] if has_jimage_cds else []),
        "ristretto-int",
        *(["ristretto-int-cds"] if has_jimage_cds else []),
    ]
    cwasm_path: Path | None = None
    wasm_jdk_resolved = args.wasm_jdk.resolve() if args.wasm_jdk else None
    if args.wasmtime and args.wasmtime.is_file() and args.wasm.is_file():
        runtimes.append("ristretto-wasi")
        cwasm_candidate = cds_dir / "standard_bench.cwasm"
        compile_proc = subprocess.run(
            [
                str(args.wasmtime),
                "compile",
                "-W", "max-wasm-stack=8388608",
                "-W", "component-model-async",
                "-o", str(cwasm_candidate),
                str(args.wasm),
            ],
            capture_output=True,
            text=True,
        )
        if compile_proc.returncode == 0 and cwasm_candidate.is_file():
            cwasm_path = cwasm_candidate
            runtimes.append("ristretto-wasi-aot")

    groups: dict[str, dict[str, dict[str, object]]] = {b: {} for b, _, _ in BENCHMARKS}
    for bench_name, expected, _ in BENCHMARKS:
        # Dump a fresh native CDS archive for this workload before measuring *-cds runtimes
        # (jimage-backed CDS applies to modular JDKs 11, 17, 21, and 25).
        cds_archive: Path | None = None
        if has_jimage_cds:
            cds_archive = cds_dir / f"{bench_name}_native.rcds"
            dump_env = dict(os.environ)
            dump_env["RISTRETTO_CDS_DUMP"] = "1"
            dump_env["RISTRETTO_CDS_ARCHIVE"] = str(cds_archive)
            dump_cmd = [
                str(args.ristretto),
                str(jdk),
                str(classes),
                str(args.heap_mib),
                str(args.workers),
                "int",
                bench_name,
            ]
            _ = measure_one(dump_cmd, expected, args.timeout, env=dump_env)

        wasi_cds_archive: Path | None = None
        if cwasm_path is not None and args.wasmtime is not None:
            wasi_cds_candidate = cds_dir / f"{bench_name}_wasi.rcds"
            guest_jdk = wasm_jdk_resolved or jdk
            wasi_dump_cmd = [
                str(args.wasmtime),
                "run",
                "--allow-precompiled",
                "-W", "max-wasm-stack=8388608",
                "-W", "component-model-async",
                "-S", "p3",
                "-S", "http",
                "--dir", f"{guest_jdk}::/jdk",
                "--dir", f"{classes}::/classes",
                "--dir", f"{cds_dir}::/cds",
                "--env", "RISTRETTO_CDS_DUMP=1",
                "--env", f"RISTRETTO_CDS_ARCHIVE=/cds/{wasi_cds_candidate.name}",
                str(cwasm_path),
                "/jdk", "/classes", str(args.heap_mib), "0", "int", bench_name,
            ]
            try:
                _ = measure_one(wasi_dump_cmd, expected, args.timeout)
                if wasi_cds_candidate.is_file():
                    wasi_cds_archive = wasi_cds_candidate
            except RuntimeError:
                wasi_cds_archive = None

        rt_cmds: dict[str, tuple[list[str], dict[str, str]]] = {}
        samples_by_rt: dict[str, list[float]] = {rt: [] for rt in runtimes}
        for rt in runtimes:
            cmd, env = build_cmd(
                rt,
                bench_name,
                jdk,
                classes,
                args.heap_mib,
                args.workers,
                args.ristretto,
                args.wasm,
                cwasm_path,
                args.wasmtime,
                wasm_jdk_resolved,
                cds_archive,
                wasi_cds_archive,
            )
            rt_cmds[rt] = (cmd, env)
            # 1 untimed OS page-cache warmup run so disk cache state is uniform across runtimes
            _ = measure_one(cmd, expected, args.timeout, env=env)

        # Interleave runtimes across repeats to eliminate CPU-frequency / thermal drift bias.
        for _ in range(args.repeats):
            for rt in runtimes:
                cmd, env = rt_cmds[rt]
                samples_by_rt[rt].append(measure_one(cmd, expected, args.timeout, env=env))

        for rt in runtimes:
            samples = samples_by_rt[rt]
            med = statistics.median(samples)
            groups[bench_name][rt] = {
                "samples_ms": [round(s, 2) for s in samples],
                "median_ms": round(med, 2),
                "min_ms": round(min(samples), 2),
                "max_ms": round(max(samples), 2),
            }
            print(f"{bench_name:20s} {rt:20s} med={med:7.1f} ms  min={min(samples):7.1f} ms", flush=True)

    payload = {
        "schema_version": 1,
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "os": f"{platform.system()}-{platform.release()}-{platform.machine()}",
        "repeats": args.repeats,
        "runtimes": runtimes,
        "benchmarks": [
            {"name": name, "description": desc} for name, _, desc in BENCHMARKS
        ],
        "groups": groups,
    }
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    render_svg(payload, args.out_svg)
    print(f"Wrote startup results to {args.out_json} and chart to {args.out_svg}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
