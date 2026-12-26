#!/usr/bin/env python3
"""Zero-vendor Renaissance Suite (MIT bundle) benchmark harness for Ristretto vs OpenJDK 25.

Stresses modern JVM features: Streams, lambdas, ForkJoinPool, CompletableFuture, invokedynamic,
concurrent collections, and Scala/Akka workloads.
"""
from __future__ import annotations

import argparse
import hashlib
import json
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

RENAISSANCE_VERSION = "0.16.0"
RENAISSANCE_URL = (
    f"https://github.com/renaissance-benchmarks/renaissance/releases/download/"
    f"v{RENAISSANCE_VERSION}/renaissance-mit-{RENAISSANCE_VERSION}.jar"
)
# Renaissance 0.16.0 requires Java 11+.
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
    "fj-kmeans",
    "future-genetic",
    "mnemonics",
    "par-mnemonics",
    "scrabble",
    "rx-scrabble",
    "page-rank",
    "chi-square",
    "naive-bayes",
    "gauss-mix",
    "reactors",
    "dotty",
    "finagle-http",
    "als",
)

ITER_RE = re.compile(
    r"======\s+(?P<bench>\S+)\s+\([^)]*\),\s+iteration\s+(?P<iter>\d+)\s+completed\s+\((?P<ms>[0-9.]+)\s+ms\)\s+======"
)


def parse_renaissance_output(output: str) -> dict[str, object]:
    """Parse Renaissance console output iteration times in milliseconds."""
    iters = [float(m.group("ms")) for m in ITER_RE.finditer(output)]
    steady = iters[len(iters) // 2 :] if len(iters) >= 4 else iters
    return {
        "iterations_ms": iters,
        "steady_median_ms": round(statistics.median(steady), 3) if steady else None,
        "passed": len(iters) > 0,
    }


def build_renaissance_command(
    *,
    runtime: str,
    jdk: Path,
    ristretto_java: Path | None,
    jar: Path,
    workload: str,
    repetitions: int,
    heap_mib: int,
    json_out: Path,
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
        str(jar),
        "-r",
        str(repetitions),
        "--json",
        str(json_out),
        workload,
    ])
    return cmd


def ensure_renaissance_jar(cache_dir: Path, url: str = RENAISSANCE_URL, sha256: str | None = None) -> Path:
    dest = cache_dir / f"renaissance-mit-{RENAISSANCE_VERSION}.jar"
    cache_dir.mkdir(parents=True, exist_ok=True)
    if dest.is_file():
        if not sha256 or hashlib.sha256(dest.read_bytes()).hexdigest().lower() == sha256.lower():
            return dest
        dest.unlink()
    tmp = dest.with_suffix(".jar.tmp")
    req = urllib.request.Request(url, headers={"User-Agent": "ristretto-renaissance-harness/1.0"})
    with urllib.request.urlopen(req, timeout=300) as resp, tmp.open("wb") as out:
        shutil.copyfileobj(resp, out)
    if sha256:
        actual = hashlib.sha256(tmp.read_bytes()).hexdigest().lower()
        if actual != sha256.lower():
            tmp.unlink(missing_ok=True)
            raise RuntimeError(f"SHA-256 mismatch for Renaissance jar: expected {sha256}, got {actual}")
    tmp.replace(dest)
    return dest


def to_bencher_bmf(records: list[dict[str, object]]) -> dict[str, dict[str, dict[str, float]]]:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for rec in records:
        if rec.get("runtime") == "ristretto-jit" and rec.get("ok") and rec.get("steady_median_ms") is not None:
            bmf[f"renaissance/{rec['workload']}"] = {
                "latency": {"value": float(rec["steady_median_ms"])}
            }
    return bmf


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run Renaissance Suite on Ristretto vs OpenJDK (Java 11-25)")
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--java-version", choices=SUPPORTED_LTS, default=None)
    parser.add_argument("--ristretto-java", type=Path, default=None)
    parser.add_argument("--jar", type=Path, default=None)
    parser.add_argument("--sha256", type=str, default=None)
    parser.add_argument("--runtimes", nargs="+", default=["ristretto-jit", "openjdk-c2"])
    parser.add_argument("--workloads", nargs="+", choices=DEFAULT_WORKLOADS, default=list(DEFAULT_WORKLOADS))
    parser.add_argument("--repetitions", type=int, default=6)
    parser.add_argument("--heap-mib", type=int, default=1024)
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--out-bmf", type=Path, default=None)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    jar = args.jar.resolve() if args.jar else ensure_renaissance_jar(CACHE_DIR, sha256=args.sha256)
    raw_dir = args.out_json.resolve().parent / f"renaissance-raw-java{java_version}"
    raw_dir.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)
    records = []
    failures = 0
    for wl in args.workloads:
        for rt in args.runtimes:
            ren_json = raw_dir / f"{wl}-{rt}.json"
            cmd = build_renaissance_command(
                runtime=rt,
                jdk=jdk,
                ristretto_java=args.ristretto_java.resolve() if args.ristretto_java else None,
                jar=jar,
                workload=wl,
                repetitions=args.repetitions,
                heap_mib=args.heap_mib,
                json_out=ren_json,
            )
            t0 = time.perf_counter()
            proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=args.timeout)
            wall_s = round(time.perf_counter() - t0, 3)
            parsed = parse_renaissance_output(proc.stdout + "\n" + proc.stderr)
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
            print(f"[{'OK' if ok else 'FAIL'}] renaissance/{wl} (java{java_version}/{rt}) steady={parsed['steady_median_ms']}ms")

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "suite": "renaissance",
                "version": RENAISSANCE_VERSION,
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
