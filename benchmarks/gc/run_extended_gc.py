#!/usr/bin/env python3
"""Runner for extended GC regimes (high live-set occupancy, mutator x worker scaling matrix,
dense old-to-young mutation, reference processing, and RSS memory-uncommit measurement) across
all supported Java LTS releases (8, 11, 17, 21, 25).

Pure Python 3.11+ standard library only.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
BUILD_DIR = HERE / "build" / "extended_classes"

SUPPORTED_LTS = ("8", "11", "17", "21", "25")

WORKLOADS = (
    "high-occupancy",
    "scaling-matrix",
    "dense-old-to-young",
    "references",
    "rss-uncommit",
)

OPENJDK_GCS = {
    "openjdk-g1": ["-XX:+UseG1GC"],
    "openjdk-zgc": ["-XX:+UseZGC"],
    "openjdk-shenandoah": ["-XX:+UseShenandoahGC"],
    "openjdk-parallel": ["-XX:+UseParallelGC"],
}

# Minimum Java LTS major version supporting each OpenJDK GC collector in production.
OPENJDK_GC_MIN_JAVA = {
    "openjdk-g1": 8,
    "openjdk-parallel": 8,
    "openjdk-shenandoah": 11,
    "openjdk-zgc": 17,
}


def exe(name: str) -> str:
    return f"{name}.exe" if os.name == "nt" else name


def detect_java_version(jdk: Path) -> str:
    release_file = jdk / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "8" if not (jdk / "lib" / "modules").is_file() else "25"


def filter_runtimes_for_java(runtimes: list[str], java_version: str) -> list[str]:
    """Filter out OpenJDK collectors unavailable on `java_version` while keeping `ristretto`."""
    major = int(java_version)
    return [
        rt
        for rt in runtimes
        if rt == "ristretto" or OPENJDK_GC_MIN_JAVA.get(rt, 8) <= major
    ]


def compile_extended_bench(jdk: Path, out_dir: Path = BUILD_DIR, java_version: str | None = None) -> Path:
    ver = java_version or detect_java_version(jdk)
    javac = jdk / "bin" / exe("javac")
    out_dir.mkdir(parents=True, exist_ok=True)
    release_flags = ["-source", "8", "-target", "8"] if ver == "8" else ["--release", "8"]
    subprocess.run(
        [str(javac), *release_flags, "-d", str(out_dir), str(HERE / "GcExtendedBench.java")],
        check=True,
    )
    return out_dir


def parse_extended_stdout(stdout: str) -> dict[str, object] | None:
    for line in stdout.splitlines():
        if line.startswith("GC_EXT_RESULT "):
            return json.loads(line[len("GC_EXT_RESULT "):])
    return None


def build_command(
    runtime: str,
    jdk: Path,
    ristretto_java: Path | None,
    classes_dir: Path,
    heap_mib: int,
    gc_workers: int,
    workload_args: list[str],
) -> list[str]:
    if runtime == "ristretto":
        if ristretto_java is None:
            raise ValueError("ristretto_java binary path required for ristretto runtime")
        return [
            str(ristretto_java),
            f"-Xms{heap_mib}m",
            f"-Xmx{heap_mib}m",
            f"-XX:ParallelGCThreads={gc_workers}",
            "-cp",
            str(classes_dir),
            "GcExtendedBench",
            *workload_args,
        ]
    if runtime in OPENJDK_GCS:
        return [
            str(jdk / "bin" / exe("java")),
            *OPENJDK_GCS[runtime],
            f"-Xms{heap_mib}m",
            f"-Xmx{heap_mib}m",
            f"-XX:ParallelGCThreads={gc_workers}",
            "-cp",
            str(classes_dir),
            "GcExtendedBench",
            *workload_args,
        ]
    raise ValueError(f"Unsupported runtime: {runtime}")


def run_case(cmd: list[str], timeout: int, env: dict[str, str] | None = None) -> dict[str, object]:
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=timeout)
    wall_s = time.perf_counter() - t0
    parsed = parse_extended_stdout(proc.stdout)
    return {
        "returncode": proc.returncode,
        "wall_seconds": round(wall_s, 4),
        "result": parsed,
        "stderr": proc.stderr[-1000:] if proc.returncode != 0 else "",
    }


def expand_schedule(
    workloads: list[str],
    heap_mib: int,
    occupancy_pct: int,
    mutators_list: list[int],
    workers_list: list[int],
    seconds: int,
) -> list[tuple[str, int, list[str]]]:
    """Return `(case_label, gc_workers, java_args)` entries for the configured matrix."""
    cases: list[tuple[str, int, list[str]]] = []
    for wl in workloads:
        if wl == "high-occupancy":
            for w in workers_list:
                cases.append((
                    f"high-occupancy/heap{heap_mib}m/occ{occupancy_pct}/w{w}",
                    w,
                    ["high-occupancy", str(heap_mib), str(occupancy_pct), str(seconds)],
                ))
        elif wl == "scaling-matrix":
            for m in mutators_list:
                for w in workers_list:
                    cases.append((
                        f"scaling-matrix/m{m}_w{w}",
                        w,
                        ["scaling-matrix", str(m), str(seconds)],
                    ))
        elif wl == "dense-old-to-young":
            for w in workers_list:
                cases.append((f"dense-old-to-young/w{w}", w, ["dense-old-to-young", str(seconds)]))
        elif wl == "references":
            for w in workers_list:
                cases.append((f"references/w{w}", w, ["references", str(seconds)]))
        elif wl == "rss-uncommit":
            burst_mib = max(32, heap_mib // 2)
            for w in workers_list:
                cases.append((
                    f"rss-uncommit/burst{burst_mib}m/w{w}",
                    w,
                    ["rss-uncommit", str(burst_mib), str(max(2, seconds // 2))],
                ))
    return cases


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run extended GC regimes against OpenJDK (Java 8-25)")
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--java-version", choices=SUPPORTED_LTS, default=None)
    parser.add_argument("--ristretto-java", type=Path, default=None)
    parser.add_argument("--runtimes", nargs="+", default=["ristretto", "openjdk-g1", "openjdk-zgc"])
    parser.add_argument("--workloads", nargs="+", choices=WORKLOADS, default=list(WORKLOADS))
    parser.add_argument("--heap-mib", type=int, default=512)
    parser.add_argument("--occupancy-pct", type=int, default=60)
    parser.add_argument("--mutators", nargs="+", type=int, default=[1, 2, 4, 8])
    parser.add_argument("--workers", nargs="+", type=int, default=[1, 2, 4])
    parser.add_argument("--seconds", type=int, default=5)
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--out-json", type=Path, required=True)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    runtimes = filter_runtimes_for_java(args.runtimes, java_version)
    classes = compile_extended_bench(jdk, java_version=java_version)
    schedule = expand_schedule(
        args.workloads,
        args.heap_mib,
        args.occupancy_pct,
        args.mutators,
        args.workers,
        args.seconds,
    )

    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    records = []
    failures = 0
    for label, gc_workers, wl_args in schedule:
        for rt in runtimes:
            cmd = build_command(
                rt,
                jdk,
                args.ristretto_java.resolve() if args.ristretto_java else None,
                classes,
                args.heap_mib,
                gc_workers,
                wl_args,
            )
            outcome = run_case(cmd, args.timeout, env=env)
            ok = outcome["returncode"] == 0 and outcome["result"] is not None
            if not ok:
                failures += 1
            records.append({
                "case": label,
                "runtime": rt,
                "java_version": java_version,
                "gc_workers": gc_workers,
                "ok": ok,
                **outcome,
            })
            print(f"[{'OK' if ok else 'FAIL'}] java{java_version} {rt} {label} ({outcome['wall_seconds']}s)")

    payload = {
        "schema_version": 1,
        "java_version": java_version,
        "heap_mib": args.heap_mib,
        "occupancy_pct": args.occupancy_pct,
        "mutators": args.mutators,
        "workers": args.workers,
        "failures": failures,
        "records": records,
    }
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
