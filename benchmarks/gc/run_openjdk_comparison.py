#!/usr/bin/env python3
"""Run paired GC benchmarks comparing Ristretto against all OpenJDK GC implementations.

Executes `benchmarks/gc/run.py` across all five `GcBench` workloads (`control`,
`allocation`, `roots`, `mixed`, `reference-array`) in both saturation (`rate=0`)
and scheduled-arrival (`rate>0`) regimes on identical CPU affinity, heap size,
JDK class libraries, and Java 8 bytecode, then consolidates the results into a
single `results.json` and generates SVG comparison charts via
`plot_openjdk_comparison.py`.
"""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]

DEFAULT_RUNTIMES = [
    "ristretto-candidate-jit",
    "serial",
    "parallel",
    "g1",
    "zgc",
    "shenandoah",
    "shenandoah-gen",
]

DEFAULT_WASI_RUNTIMES = [
    "wasm-candidate",
    "ristretto-candidate",
    "serial-int",
    "parallel-int",
    "g1-int",
    "zgc-int",
    "shenandoah-int",
    "shenandoah-gen-int",
]

# Scheduled-arrival offered rates (ops/s) per workload.
DEFAULT_SCHEDULED_RATES = {
    "control": 10_000_000,
    "allocation": 10_000_000,
    "roots": 5_000_000,
    "mixed": 5_000_000,
    "reference-array": 350_000,
    "multi-thread": 1_000_000,
    "fragmentation": 250_000,
}

DEFAULT_WASI_SCHEDULED_RATES = {
    "control": 100_000,
    "allocation": 100_000,
    "roots": 20_000,
    "mixed": 80_000,
    "reference-array": 40_000,
    "fragmentation": 10_000,
}

WORKLOAD_ORDER = ["control", "allocation", "roots", "mixed", "reference-array"]


def detect_cpu_model():
    if sys.platform == "darwin":
        try:
            brand = subprocess.check_output(
                ["sysctl", "-n", "machdep.cpu.brand_string"], text=True, timeout=5
            ).strip()
            if brand:
                return brand
        except (OSError, subprocess.SubprocessError):
            pass
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def detect_memory_gib():
    if sys.platform == "darwin":
        try:
            raw = subprocess.check_output(["sysctl", "-n", "hw.memsize"], text=True, timeout=5).strip()
            return round(int(raw) / (1024 ** 3), 1)
        except (OSError, ValueError, subprocess.SubprocessError):
            pass
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                kib = int(line.split()[1])
                return round(kib / (1024 * 1024), 1)
    except (OSError, ValueError):
        pass
    return None


def run_screen(run_args, output_dir, label):
    cmd = [sys.executable, str(HERE / "run.py"), *run_args, "--output", str(output_dir)]
    print(f"\n=== Running {label} -> {output_dir} ===", flush=True)
    result = subprocess.run(cmd, cwd=ROOT)
    if result.returncode != 0:
        print(f"WARNING: {label} exited with code {result.returncode}", file=sys.stderr, flush=True)
    return result.returncode


def load_summary(directory):
    summary = json.loads((directory / "summary.json").read_text())
    metadata = json.loads((directory / "metadata.json").read_text())
    raw_rows = [json.loads(line) for line in (directory / "raw.jsonl").read_text().splitlines() if line]
    return summary, metadata, raw_rows


def extract_gc_stats(raw_rows):
    """Aggregate median GC counts, HotSpot GC-phase pauses, and observed mutator stalls.

    Ristretto has no global STW rendezvous by design and therefore does not emit
    HotSpot-style `-Xlog:gc*` global STW pause lines. Rather than fabricating `0.0`
    for `gc_phase_pause_max_ms`, leave HotSpot phase-pause fields as `None` for
    Ristretto and record observed per-operation mutator stall maxima (`service_max_ms`).
    """
    from collections import defaultdict
    import statistics

    buckets = defaultdict(list)
    for row in raw_rows:
        if row.get("status") != "ok":
            continue
        obs = row.get("gc_observation") or {}
        key = (row["runtime"], row["workload"], row["rate"])
        service_max_ns = (row.get("measurement") or {}).get("service", {}).get("max_ns")
        service_max_ms = service_max_ns / 1e6 if service_max_ns is not None else None
        if "ristretto" in obs:
            buckets[key].append({
                "collections": obs["ristretto"].get("collections_completed"),
                "gc_phase_pause_count": None,
                "gc_phase_pause_max_ms": None,
                "gc_phase_pause_total_ms": None,
                "mutator_service_max_ms": service_max_ms,
            })
        elif "gc_phase_pause_ms" in obs:
            p = obs["gc_phase_pause_ms"]
            buckets[key].append({
                "collections": p.get("count"),
                "gc_phase_pause_count": p.get("count"),
                "gc_phase_pause_max_ms": p.get("max"),
                "gc_phase_pause_total_ms": p.get("total"),
                "mutator_service_max_ms": service_max_ms,
            })
    result = {}
    for key, items in buckets.items():
        cols = [x["collections"] for x in items if x["collections"] is not None]
        pmax = [x["gc_phase_pause_max_ms"] for x in items if x["gc_phase_pause_max_ms"] is not None]
        ptot = [x["gc_phase_pause_total_ms"] for x in items if x["gc_phase_pause_total_ms"] is not None]
        smax = [x["mutator_service_max_ms"] for x in items if x["mutator_service_max_ms"] is not None]
        result[key] = {
            "collections_median": statistics.median(cols) if cols else None,
            "gc_phase_pause_max_ms_median": statistics.median(pmax) if pmax else None,
            "gc_phase_pause_total_ms_median": statistics.median(ptot) if ptot else None,
            "mutator_service_max_ms_median": statistics.median(smax) if smax else None,
        }
    return result


def collect_results(run_dirs, common_meta, runtimes, workloads, scheduled_rates):
    groups = []
    failures = []
    all_integrity = True
    all_schedule_complete = True
    first_meta = None

    for label, directory in run_dirs:
        summary, metadata, raw_rows = load_summary(directory)
        if first_meta is None:
            first_meta = metadata
        if summary.get("integrity", {}).get("inputs_unchanged") is not True:
            all_integrity = False
        if summary.get("schedule_complete") is not True:
            all_schedule_complete = False
        failures.extend({**f, "phase": label} for f in summary.get("failures", []))
        gc_stats = extract_gc_stats(raw_rows)
        for group in summary.get("groups", []):
            key = (group["runtime"], group["workload"], group["rate"])
            enriched = dict(group)
            enriched["regime"] = "saturation" if group["rate"] == 0 else "scheduled"
            enriched["gc_stats"] = gc_stats.get(key, {})
            groups.append(enriched)

    return {
        "schema": 1,
        "generated_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "environment": {
            "host": platform.platform(),
            "cpu_model": detect_cpu_model(),
            "logical_cpus": os.cpu_count(),
            "memory_gib": detect_memory_gib(),
            "rustc": first_meta.get("rustc") if first_meta else None,
            "java": first_meta.get("java") if first_meta else None,
            "wasmtime": first_meta.get("wasmtime") if first_meta else None,
            "git_head": first_meta.get("git_head") if first_meta else None,
            **common_meta,
        },
        "runtimes": runtimes,
        "workloads": workloads,
        "scheduled_rates": scheduled_rates,
        "integrity_inputs_unchanged": all_integrity,
        "schedule_complete": all_schedule_complete,
        "failures": failures,
        "groups": groups,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jdk", type=Path, required=True, help="Path to JDK 24+ home")
    parser.add_argument("--wasm-jdk", type=Path, help="Optional Linux JDK home for wasm-* runtimes on non-Linux hosts")
    parser.add_argument("--ristretto", type=Path, default=ROOT / "target/release/examples/gc_compare")
    parser.add_argument("--wasm", type=Path, default=ROOT / "target/wasm32-wasip3/release/examples/gc_compare.wasm")
    parser.add_argument("--wasmtime", type=Path, help="Path to wasmtime binary (required when running wasm-* runtimes)")
    parser.add_argument("--mode", choices=["native", "wasi"], default="native",
                        help="Preset runtime/rate matrix: 'native' (JIT) or 'wasi' (WASI + interpreter tiers)")
    parser.add_argument("--cpus", type=int, nargs="+", default=[0, 2])
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--heap-mib", type=int, default=64)
    parser.add_argument("--seconds", type=int, default=5)
    parser.add_argument("--warmup", type=int, default=3)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--runtimes", nargs="+")
    parser.add_argument("--workloads", nargs="+", default=WORKLOAD_ORDER)
    parser.add_argument("--raw-dir", type=Path, required=True, help="Directory for raw run.py outputs")
    parser.add_argument("--out-json", type=Path, required=True, help="Consolidated results JSON path")
    parser.add_argument("--graphs-dir", type=Path, help="Optional directory to render SVG graphs immediately")
    parser.add_argument("--skip-scheduled", action="store_true", help="Run saturation screen only")
    args = parser.parse_args()

    if args.runtimes is None:
        args.runtimes = list(DEFAULT_WASI_RUNTIMES if args.mode == "wasi" else DEFAULT_RUNTIMES)
    rate_table = DEFAULT_WASI_SCHEDULED_RATES if args.mode == "wasi" else DEFAULT_SCHEDULED_RATES

    args.raw_dir.mkdir(parents=True, exist_ok=True)
    base_flags = [
        "--jdk", str(args.jdk),
        "--ristretto", str(args.ristretto),
        "--cpus", *[str(c) for c in args.cpus],
        "--workers", str(args.workers),
        "--heap-mib", str(args.heap_mib),
        "--seconds", str(args.seconds),
        "--warmup", str(args.warmup),
        "--repeats", str(args.repeats),
        "--timeout", str(args.timeout),
        "--seed", str(args.seed),
        "--runtimes", *args.runtimes,
    ]
    if any(r.startswith("wasm-") for r in args.runtimes):
        if args.wasmtime is None:
            parser.error("--wasmtime is required when running wasm-* runtimes")
        base_flags.extend(["--wasm", str(args.wasm), "--wasmtime", str(args.wasmtime)])
        if args.wasm_jdk is not None:
            base_flags.extend(["--wasm-jdk", str(args.wasm_jdk)])

    run_dirs = []
    sat_dir = args.raw_dir / "saturation"
    run_screen(
        [*base_flags, "--workloads", *args.workloads, "--rates", "0"],
        sat_dir,
        f"{args.mode} saturation (rate=0)",
    )
    run_dirs.append(("saturation", sat_dir))

    scheduled_rates = {w: rate_table[w] for w in args.workloads if w in rate_table}
    if not args.skip_scheduled:
        for workload in args.workloads:
            rate = scheduled_rates[workload]
            sched_dir = args.raw_dir / f"scheduled-{workload}"
            run_screen(
                [*base_flags, "--workloads", workload, "--rates", str(rate)],
                sched_dir,
                f"{args.mode} scheduled {workload} @ {rate:,}/s",
            )
            run_dirs.append((f"scheduled-{workload}", sched_dir))

    common_meta = {
        "mode": args.mode,
        "cpus": args.cpus,
        "cpu_affinity_enforced": sys.platform == "linux",
        "workers": args.workers,
        "heap_mib": args.heap_mib,
        "seconds": args.seconds,
        "warmup": args.warmup,
        "repeats": args.repeats,
        "seed": args.seed,
    }
    consolidated = collect_results(run_dirs, common_meta, args.runtimes, args.workloads, scheduled_rates)
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps(consolidated, indent=2) + "\n")
    print(f"\nWrote consolidated results to {args.out_json}", flush=True)

    if args.graphs_dir:
        plot_cmd = [sys.executable, str(HERE / "plot_openjdk_comparison.py"), str(args.out_json), "--output", str(args.graphs_dir)]
        if args.mode == "wasi":
            plot_cmd.extend(["--prefix", "wasi_"])
        subprocess.run(plot_cmd, cwd=ROOT, check=True)
    return 1 if consolidated["failures"] else 0


if __name__ == "__main__":
    sys.exit(main())
