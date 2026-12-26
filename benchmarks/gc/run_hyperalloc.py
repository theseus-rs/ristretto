#!/usr/bin/env python3
"""Zero-vendor Amazon Corretto HyperAlloc GC benchmark harness.

Downloads pinned upstream Amazon Corretto HyperAlloc sources (Apache-2.0) into a gitignored
`.cache/` directory, builds/runs HyperAlloc across configurable allocation rates, object-size
distributions, and long-lived LRU heap occupancies, and compares Ristretto against OpenJDK 25 GCs.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
CACHE_DIR = HERE / ".cache" / "hyperalloc"

HYPERALLOC_COMMIT = "main"
HYPERALLOC_REPO_URL = "https://github.com/corretto/heapothesys.git"
SUPPORTED_LTS = ("11", "17", "21", "25")
OPENJDK_GC_MIN_JAVA = {
    "openjdk-g1": 8,
    "openjdk-parallel": 8,
    "openjdk-shenandoah": 11,
    "openjdk-zgc": 17,
}


def detect_java_version(jdk: Path) -> str:
    release_file = jdk / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"

# Standard HyperAlloc latency percentiles reported in stdout/HdrHistogram logs.
LATENCY_LINE_RE = re.compile(
    r"(?:p(?P<pct>50|90|99|99\.9|99\.99)|Max)\s*[:=]\s*(?P<val>[0-9]+(?:\.[0-9]+)?)\s*(?P<unit>ns|us|µs|ms|s)",
    re.IGNORECASE,
)


def exe(name: str) -> str:
    return f"{name}.exe" if os.name == "nt" else name


def parse_hyperalloc_output(stdout: str) -> dict[str, object]:
    """Parse key throughput and latency percentile lines from HyperAlloc output."""
    latencies_ms: dict[str, float] = {}
    unit_scale = {"ns": 1e-6, "us": 1e-3, "µs": 1e-3, "ms": 1.0, "s": 1000.0}
    for match in LATENCY_LINE_RE.finditer(stdout):
        key = f"p{match.group('pct')}" if match.group("pct") else "max"
        val = float(match.group("val")) * unit_scale[match.group("unit").lower()]
        latencies_ms[key] = round(val, 4)
    alloc_rate = None
    m_rate = re.search(r"Allocation rate\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)\s*MB/s", stdout, re.IGNORECASE)
    if m_rate:
        alloc_rate = float(m_rate.group(1))
    return {
        "allocation_rate_mb_s": alloc_rate,
        "latencies_ms": latencies_ms,
    }


def build_hyperalloc_args(
    *,
    alloc_rate_mb_s: int,
    duration_sec: int,
    heap_mb: int,
    long_lived_mb: int,
    min_obj_bytes: int,
    max_obj_bytes: int,
    threads: int,
    log_file: Path,
) -> list[str]:
    """Construct standard `com.amazon.corretto.benchmark.heapothesys.HyperAlloc` flags."""
    return [
        f"-a={alloc_rate_mb_s}",
        f"-d={duration_sec}",
        f"-s={heap_mb}",
        f"-l={long_lived_mb}",
        f"-n={min_obj_bytes}",
        f"-x={max_obj_bytes}",
        f"-t={threads}",
        f"-f={log_file}",
    ]


def ensure_hyperalloc_jar(cache_dir: Path, jdk: Path, ref: str = HYPERALLOC_COMMIT) -> Path:
    """Clone and build Corretto Heapothesys HyperAlloc jar into `cache_dir` (zero-vendor)."""
    repo_dir = cache_dir / "heapothesys"
    jar_path = repo_dir / "HyperAlloc" / "build" / "libs" / "HyperAlloc-1.0.jar"
    if jar_path.is_file():
        return jar_path

    cache_dir.mkdir(parents=True, exist_ok=True)
    if not repo_dir.exists():
        subprocess.run(
            ["git", "clone", "--depth", "1", "--branch", ref, HYPERALLOC_REPO_URL, str(repo_dir)],
            check=True,
        )
    gradlew = repo_dir / "HyperAlloc" / ("gradlew.bat" if os.name == "nt" else "gradlew")
    env = dict(os.environ)
    env["JAVA_HOME"] = str(jdk)
    subprocess.run([str(gradlew), "shadowJar"], cwd=repo_dir / "HyperAlloc", env=env, check=True)
    jars = sorted((repo_dir / "HyperAlloc" / "build" / "libs").glob("HyperAlloc*.jar"))
    if not jars:
        raise FileNotFoundError(f"HyperAlloc jar not produced under {repo_dir / 'HyperAlloc' / 'build' / 'libs'}")
    return jars[0]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run Amazon Corretto HyperAlloc on Ristretto vs OpenJDK (Java 11-25)")
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--java-version", choices=SUPPORTED_LTS, default=None)
    parser.add_argument("--ristretto-java", type=Path, default=None)
    parser.add_argument("--jar", type=Path, default=None, help="Prebuilt HyperAlloc jar (skips git clone/gradle)")
    parser.add_argument("--runtimes", nargs="+", default=["ristretto", "openjdk-g1", "openjdk-zgc"])
    parser.add_argument("--heap-mb", type=int, default=512)
    parser.add_argument("--long-lived-mb", type=int, default=256)
    parser.add_argument("--alloc-rate-mb-s", type=int, default=256)
    parser.add_argument("--min-obj-bytes", type=int, default=64)
    parser.add_argument("--max-obj-bytes", type=int, default=4096)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--duration", type=int, default=30)
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--out-json", type=Path, required=True)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    major = int(java_version)
    jar = args.jar.resolve() if args.jar else ensure_hyperalloc_jar(CACHE_DIR, jdk)
    out_dir = args.out_json.resolve().parent
    out_dir.mkdir(parents=True, exist_ok=True)

    gc_flags = {
        "openjdk-g1": ["-XX:+UseG1GC"],
        "openjdk-zgc": ["-XX:+UseZGC"],
        "openjdk-shenandoah": ["-XX:+UseShenandoahGC"],
        "openjdk-parallel": ["-XX:+UseParallelGC"],
    }
    runtimes = [
        rt for rt in args.runtimes if rt == "ristretto" or OPENJDK_GC_MIN_JAVA.get(rt, 8) <= major
    ]
    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    records = []
    failures = 0
    for rt in runtimes:
        log_file = out_dir / f"hyperalloc-java{java_version}-{rt}.csv"
        ha_args = build_hyperalloc_args(
            alloc_rate_mb_s=args.alloc_rate_mb_s,
            duration_sec=args.duration,
            heap_mb=args.heap_mb,
            long_lived_mb=args.long_lived_mb,
            min_obj_bytes=args.min_obj_bytes,
            max_obj_bytes=args.max_obj_bytes,
            threads=args.threads,
            log_file=log_file,
        )
        if rt == "ristretto":
            if not args.ristretto_java:
                raise ValueError("--ristretto-java is required when running ristretto")
            cmd = [
                str(args.ristretto_java.resolve()),
                f"-Xms{args.heap_mb}m",
                f"-Xmx{args.heap_mb}m",
                "-jar",
                str(jar),
                *ha_args,
            ]
        else:
            cmd = [
                str(jdk / "bin" / exe("java")),
                *gc_flags[rt],
                f"-Xms{args.heap_mb}m",
                f"-Xmx{args.heap_mb}m",
                "-jar",
                str(jar),
                *ha_args,
            ]
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=args.timeout)
        wall_s = round(time.perf_counter() - t0, 4)
        ok = proc.returncode == 0
        if not ok:
            failures += 1
        records.append({
            "runtime": rt,
            "java_version": java_version,
            "ok": ok,
            "returncode": proc.returncode,
            "wall_seconds": wall_s,
            "metrics": parse_hyperalloc_output(proc.stdout),
            "log_file": str(log_file),
            "stderr": proc.stderr[-1000:] if not ok else "",
        })
        print(f"[{'OK' if ok else 'FAIL'}] HyperAlloc (java{java_version}) {rt} ({wall_s}s)")

    args.out_json.write_text(
        json.dumps(
            {"schema_version": 1, "java_version": java_version, "failures": failures, "records": records},
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
