#!/usr/bin/env python3
"""Zero-vendor DaCapo 23.11 Chopin application benchmark harness for Ristretto vs OpenJDK 25.

Downloads pinned DaCapo Chopin distribution into a gitignored `.cache/` directory, runs selected
real-world Java applications with Chopin's built-in latency metering, and emits structured JSON
and optional Bencher Metric Format (BMF) JSON.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import time
import urllib.request

HERE = Path(__file__).resolve().parent
CACHE_DIR = HERE / ".cache"

DACAPO_VERSION = "23.11-MR2-chopin"
DACAPO_URL = (
    f"https://download.dacapobench.org/chopin/dacapo-{DACAPO_VERSION}.jar"
)
# DaCapo 23.11 Chopin requires Java 11+.
SUPPORTED_LTS = ("11", "17", "21", "25")


def detect_java_version(jdk: Path) -> str:
    release_file = jdk / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"

DEFAULT_WORKLOADS = (
    "avrora",
    "batik",
    "fop",
    "h2",
    "luindex",
    "lusearch",
    "pmd",
    "sunflow",
    "xalan",
    "zxing",
)

ALL_WORKLOADS = (
    *DEFAULT_WORKLOADS,
    "biojava",
    "eclipse",
    "graphchi",
    "jme",
    "jython",
    "spring",
)

PASSED_MS_RE = re.compile(
    r"=====\s+DaCapo\s+\S+\s+(?P<bench>\S+)\s+PASSED\s+in\s+(?P<ms>\d+)\s+msec\s+====="
)
WARMUP_MS_RE = re.compile(
    r"=====\s+DaCapo\s+\S+\s+(?P<bench>\S+)\s+completed\s+warmup\s+(?P<iter>\d+)\s+in\s+(?P<ms>\d+)\s+msec\s+====="
)


def parse_dacapo_output(output: str) -> dict[str, object]:
    """Parse DaCapo warmup and final measured iteration durations in milliseconds."""
    warmups = [int(m.group("ms")) for m in WARMUP_MS_RE.finditer(output)]
    measured = [int(m.group("ms")) for m in PASSED_MS_RE.finditer(output)]
    return {
        "warmup_ms": warmups,
        "measured_ms": measured,
        "median_ms": round(statistics.median(measured), 3) if measured else None,
        "passed": len(measured) > 0,
    }


def build_dacapo_command(
    *,
    runtime: str,
    jdk: Path,
    ristretto_java: Path | None,
    dacapo_jar: Path,
    workload: str,
    size: str,
    iterations: int,
    heap_mib: int,
    scratch_dir: Path,
) -> list[str]:
    exe = "java.exe" if os.name == "nt" else "java"
    if runtime == "ristretto-jit":
        if ristretto_java is None:
            raise ValueError("--ristretto-java is required for ristretto-jit")
        cmd = [str(ristretto_java), f"-Xms{heap_mib}m", f"-Xmx{heap_mib}m"]
    elif runtime == "openjdk-c2":
        cmd = [str(jdk / "bin" / exe), f"-Xms{heap_mib}m", f"-Xmx{heap_mib}m"]
    elif runtime == "openjdk-c1":
        cmd = [str(jdk / "bin" / exe), "-XX:TieredStopAtLevel=1", f"-Xms{heap_mib}m", f"-Xmx{heap_mib}m"]
    else:
        raise ValueError(f"Unsupported runtime: {runtime}")

    cmd.extend([
        "-jar",
        str(dacapo_jar),
        "--size",
        size,
        "--iterations",
        str(iterations),
        "--scratch-directory",
        str(scratch_dir),
        "--no-pre-iteration-gc",
        workload,
    ])
    return cmd


def ensure_dacapo_jar(cache_dir: Path, url: str = DACAPO_URL, sha256: str | None = None) -> Path:
    dest = cache_dir / f"dacapo-{DACAPO_VERSION}.jar"
    cache_dir.mkdir(parents=True, exist_ok=True)
    if dest.is_file():
        if not sha256 or hashlib.sha256(dest.read_bytes()).hexdigest().lower() == sha256.lower():
            return dest
        dest.unlink()
    tmp = dest.with_suffix(".jar.tmp")
    req = urllib.request.Request(url, headers={"User-Agent": "ristretto-dacapo-harness/1.0"})
    with urllib.request.urlopen(req, timeout=300) as resp, tmp.open("wb") as out:
        shutil.copyfileobj(resp, out)
    if sha256:
        actual = hashlib.sha256(tmp.read_bytes()).hexdigest().lower()
        if actual != sha256.lower():
            tmp.unlink(missing_ok=True)
            raise RuntimeError(f"SHA-256 mismatch for DaCapo jar: expected {sha256}, got {actual}")
    tmp.replace(dest)
    return dest


def to_bencher_bmf(records: list[dict[str, object]]) -> dict[str, dict[str, dict[str, float]]]:
    """Export DaCapo median latency measurements in Bencher Metric Format (BMF)."""
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for rec in records:
        if rec.get("runtime") == "ristretto-jit" and rec.get("ok") and rec.get("median_ms") is not None:
            key = f"dacapo/{rec['workload']}"
            bmf[key] = {"latency": {"value": float(rec["median_ms"])}}
    return bmf


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run DaCapo 23.11 Chopin on Ristretto vs OpenJDK (Java 11-25)")
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--java-version", choices=SUPPORTED_LTS, default=None)
    parser.add_argument("--ristretto-java", type=Path, default=None)
    parser.add_argument("--jar", type=Path, default=None)
    parser.add_argument("--sha256", type=str, default=None)
    parser.add_argument("--runtimes", nargs="+", default=["ristretto-jit", "openjdk-c2"])
    parser.add_argument("--workloads", nargs="+", choices=ALL_WORKLOADS, default=list(DEFAULT_WORKLOADS))
    parser.add_argument("--size", choices=("small", "default", "large"), default="default")
    parser.add_argument("--iterations", type=int, default=5)
    parser.add_argument("--heap-mib", type=int, default=1024)
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--out-bmf", type=Path, default=None)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    jar = args.jar.resolve() if args.jar else ensure_dacapo_jar(CACHE_DIR, sha256=args.sha256)
    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)
    records = []
    failures = 0
    for wl in args.workloads:
        for rt in args.runtimes:
            scratch = CACHE_DIR / "scratch" / f"java{java_version}-{wl}-{rt}"
            if scratch.exists():
                shutil.rmtree(scratch, ignore_errors=True)
            scratch.mkdir(parents=True, exist_ok=True)
            cmd = build_dacapo_command(
                runtime=rt,
                jdk=jdk,
                ristretto_java=args.ristretto_java.resolve() if args.ristretto_java else None,
                dacapo_jar=jar,
                workload=wl,
                size=args.size,
                iterations=args.iterations,
                heap_mib=args.heap_mib,
                scratch_dir=scratch,
            )
            t0 = time.perf_counter()
            proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=args.timeout)
            wall_s = round(time.perf_counter() - t0, 3)
            parsed = parse_dacapo_output(proc.stdout + "\n" + proc.stderr)
            ok = proc.returncode == 0 and bool(parsed["passed"])
            if not ok:
                failures += 1
            records.append({
                "workload": wl,
                "runtime": rt,
                "java_version": java_version,
                "ok": ok,
                "returncode": proc.returncode,
                "wall_seconds": wall_s,
                **parsed,
            })
            print(f"[{'OK' if ok else 'FAIL'}] dacapo/{wl} (java{java_version}/{rt}) median={parsed['median_ms']}ms")

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "suite": "dacapo",
                "version": DACAPO_VERSION,
                "java_version": java_version,
                "failures": failures,
                "records": records,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    if args.out_bmf:
        args.out_bmf.parent.mkdir(parents=True, exist_ok=True)
        args.out_bmf.write_text(json.dumps(to_bencher_bmf(records), indent=2) + "\n", encoding="utf-8")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
