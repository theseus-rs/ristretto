#!/usr/bin/env python3
"""Export Ristretto end-to-end benchmark JSON outputs to Bencher Metric Format (BMF)
and enforce configurable performance regression gates.

Supports outputs from:
- `benchmarks/standard/run_openjdk_comparison.py` (AWFY + SciMark 2.0)
- `benchmarks/standard/run_startup_benchmarks.py` (Cold Startup + CDS)
- `benchmarks/compiler/run_openjdk_comparison.py` (HelloWorld + JDK 25 corpus)
- `benchmarks/gc/run_openjdk_comparison.py` (GC saturation throughput & p99.9 latency)
- `benchmarks/dacapo/run_dacapo.py` (DaCapo 23.11 Chopin + per-suite geomean)
- `benchmarks/renaissance/run_renaissance.py` (Renaissance 0.16 + per-suite geomean)
- `benchmarks/jmh/run_jmh.py` (JMH subsystem microbenchmarks + per-category geomeans)
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys


def convert_standard(data: dict) -> tuple[dict, list[str]]:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    violations: list[str] = []
    mode = data.get("mode", "native")
    target_rt = "ristretto-jit" if mode == "native" else ("ristretto-wasi-jit" if mode == "wasi-jit" else "ristretto-wasi")

    for group in data.get("groups", []):
        if group.get("runtime") != target_rt:
            continue
        bench = group["benchmark"]
        med_us = group.get("steady_median_us")
        if med_us is not None:
            bmf[f"standard/{mode}/{bench}"] = {"latency": {"value": float(med_us)}}

    summary = data.get("summary_by_runtime", {}).get(target_rt, {})
    geomean = summary.get("overall_geomean_pct")
    if geomean is not None:
        bmf[f"standard/{mode}/overall_geomean_pct_of_baseline"] = {
            "throughput": {"value": float(geomean)}
        }
    return bmf, violations


def convert_startup(data: dict) -> dict:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for bench, runtimes in data.get("groups", {}).items():
        for rt, metrics in runtimes.items():
            if not rt.startswith("ristretto-"):
                continue
            med = metrics.get("median_ms")
            if med is not None:
                bmf[f"startup/{rt}/{bench}"] = {"latency": {"value": float(med)}}
    return bmf


def convert_compiler(data: dict) -> dict:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for key in ("hello_world", "jdk25_corpus", "corpus"):
        section = data.get(key)
        if not isinstance(section, dict):
            continue
        ristretto = section.get("ristretto")
        if isinstance(ristretto, dict):
            val = ristretto.get("median_ms") or ristretto.get("median_s")
            if val is not None:
                bmf[f"compiler/{key}"] = {"latency": {"value": float(val)}}
    return bmf


def convert_gc(data: dict) -> dict:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for group in data.get("groups", []):
        rt = str(group.get("runtime", ""))
        if not rt.startswith("ristretto"):
            continue
        wl = group.get("workload", "unknown")
        rate = group.get("rate", 0)
        if rate == 0 and group.get("throughput_ops_s") is not None:
            bmf[f"gc/{rt}/{wl}/saturation"] = {
                "throughput": {"value": float(group["throughput_ops_s"])}
            }
        elif rate and group.get("response_p999_us") is not None:
            bmf[f"gc/{rt}/{wl}/scheduled_p999_us"] = {
                "latency": {"value": float(group["response_p999_us"])}
            }
    return bmf


def convert_app_suite(data: dict, suite_name: str) -> dict:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    groups = data.get("groups")
    if isinstance(groups, list) and groups:
        for group in groups:
            if group.get("runtime") != "ristretto-jit":
                continue
            med = group.get("steady_median_ms")
            if med is not None:
                bmf[f"{suite_name}/{group['workload']}"] = {"latency": {"value": float(med)}}
    else:
        val_key = "steady_median_ms" if suite_name == "renaissance" else "median_ms"
        for rec in data.get("records", []):
            if rec.get("runtime") == "ristretto-jit" and rec.get("ok") and rec.get(val_key) is not None:
                bmf[f"{suite_name}/{rec['workload']}"] = {"latency": {"value": float(rec[val_key])}}

    r_sum = data.get("summary_by_runtime", {}).get("ristretto-jit", {})
    gm = r_sum.get("suite_geomean_pct")
    if gm is not None:
        bmf[f"{suite_name}/suite_geomean_pct_of_baseline"] = {
            "throughput": {"value": float(gm)}
        }
    return bmf


def convert_jmh(data: dict) -> dict:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for row in data.get("results", []):
        if row.get("ristretto_score") is None:
            continue
        short = str(row["benchmark"]).removeprefix("dev.ristretto.bench.")
        bmf[f"jmh/{short}"] = {"latency": {"value": float(row["ristretto_score"])}}
    for cat, stats in data.get("category_summary", {}).items():
        if isinstance(stats, dict) and stats.get("geomean_pct") is not None:
            bmf[f"jmh/{cat}/geomean_pct_of_openjdk"] = {
                "throughput": {"value": float(stats["geomean_pct"])}
            }
    return bmf


def check_standard_gates(
    data: dict,
    *,
    min_geomean_pct: float | None = None,
    min_floor_pct: float | None = None,
) -> list[str]:
    violations: list[str] = []
    mode = data.get("mode", "native")
    target_rt = "ristretto-jit" if mode == "native" else "ristretto-wasi-jit"
    summary = data.get("summary_by_runtime", {}).get(target_rt, {})
    geomean = summary.get("overall_geomean_pct")
    if min_geomean_pct is not None and geomean is not None and float(geomean) < min_geomean_pct:
        violations.append(
            f"Standard {mode} geomean {geomean:.2f}% fell below gate {min_geomean_pct:.2f}%"
        )
    if min_floor_pct is not None:
        for group in data.get("groups", []):
            if group.get("runtime") != target_rt:
                continue
            pct = group.get("normalized_pct")
            if pct is not None and float(pct) < min_floor_pct:
                violations.append(
                    f"Standard {mode} benchmark {group['benchmark']} ({pct:.2f}%) fell below floor {min_floor_pct:.2f}%"
                )
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Export end-to-end benchmarks to Bencher BMF JSON")
    parser.add_argument("--standard", type=Path, default=None)
    parser.add_argument("--startup", type=Path, default=None)
    parser.add_argument("--compiler", type=Path, default=None)
    parser.add_argument("--gc", type=Path, default=None)
    parser.add_argument("--dacapo", type=Path, default=None)
    parser.add_argument("--renaissance", type=Path, default=None)
    parser.add_argument("--jmh", type=Path, default=None)
    parser.add_argument("--min-standard-geomean", type=float, default=None)
    parser.add_argument("--min-standard-floor", type=float, default=None)
    parser.add_argument("--out-bmf", type=Path, required=True)
    args = parser.parse_args(argv)

    merged: dict[str, dict[str, dict[str, float]]] = {}
    violations: list[str] = []

    if args.standard and args.standard.is_file():
        std_data = json.loads(args.standard.read_text(encoding="utf-8"))
        bmf, std_v = convert_standard(std_data)
        merged.update(bmf)
        violations.extend(std_v)
        violations.extend(
            check_standard_gates(
                std_data,
                min_geomean_pct=args.min_standard_geomean,
                min_floor_pct=args.min_standard_floor,
            )
        )
    if args.startup and args.startup.is_file():
        merged.update(convert_startup(json.loads(args.startup.read_text(encoding="utf-8"))))
    if args.compiler and args.compiler.is_file():
        merged.update(convert_compiler(json.loads(args.compiler.read_text(encoding="utf-8"))))
    if args.gc and args.gc.is_file():
        merged.update(convert_gc(json.loads(args.gc.read_text(encoding="utf-8"))))
    if args.dacapo and args.dacapo.is_file():
        merged.update(convert_app_suite(json.loads(args.dacapo.read_text(encoding="utf-8")), "dacapo"))
    if args.renaissance and args.renaissance.is_file():
        merged.update(convert_app_suite(json.loads(args.renaissance.read_text(encoding="utf-8")), "renaissance"))
    if args.jmh and args.jmh.is_file():
        merged.update(convert_jmh(json.loads(args.jmh.read_text(encoding="utf-8"))))

    args.out_bmf.parent.mkdir(parents=True, exist_ok=True)
    args.out_bmf.write_text(json.dumps(merged, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"Exported {len(merged)} Bencher BMF metrics to {args.out_bmf}")
    for v in violations:
        print(f"GATE VIOLATION: {v}", file=sys.stderr)
    return 1 if violations else 0


if __name__ == "__main__":
    raise SystemExit(main())
