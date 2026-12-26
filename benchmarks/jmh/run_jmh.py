#!/usr/bin/env python3
"""Build and run Ristretto's JMH subsystem benchmark suite against OpenJDK across Java LTS 8-25.

Covers (gated by LTS profile):
- Java 8+:  MethodHandle/SwitchPoint/Reflection/Streams/BigInteger/Regex/String
- Java 11+: + VarHandle, NIO/Crypto/HTTP Client & Server
- Java 17+: + Vector API SIMD (`jdk.incubator.vector`)
- Java 21+: + Virtual Threads & Concurrency
- Java 25:  + Finalized Foreign Function & Memory (FFM) API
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
SUPPORTED_LTS = ("8", "11", "17", "21", "25")


def detect_java_version(jdk: Path) -> str:
    release_file = jdk / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"


def build_jmh_jar(jdk: Path, java_version: str = "25") -> Path:
    jar = HERE / "target" / "benchmarks.jar"
    env = dict(os.environ)
    env["JAVA_HOME"] = str(jdk)
    subprocess.run(
        ["mvn", "-B", "-q", "clean", "package", f"-Pjava{java_version}"],
        cwd=HERE,
        env=env,
        check=True,
    )
    if not jar.is_file():
        raise FileNotFoundError(f"Expected JMH uber-jar at {jar}")
    return jar


def build_jmh_command(
    *,
    java_bin: Path,
    jar: Path,
    result_json: Path,
    pattern: str,
    forks: int,
    warmup_iters: int,
    measure_iters: int,
    heap_mib: int,
    java_version: str = "25",
) -> list[str]:
    major = int(java_version)
    cmd = [
        str(java_bin),
        f"-Xms{heap_mib}m",
        f"-Xmx{heap_mib}m",
    ]
    if major >= 17:
        cmd.extend(["--add-modules", "jdk.incubator.vector"])
    if major >= 21:
        cmd.append("--enable-native-access=ALL-UNNAMED")
    cmd.extend([
        "-jar",
        str(jar),
        pattern,
        "-f",
        str(forks),
        "-wi",
        str(warmup_iters),
        "-i",
        str(measure_iters),
        "-rf",
        "json",
        "-rff",
        str(result_json),
    ])
    return cmd


def compare_jmh_results(ristretto_data: list[dict], openjdk_data: list[dict]) -> list[dict[str, object]]:
    """Pair JMH benchmark scores (AverageTime: lower is better) and compute % of OpenJDK."""
    ref_by_name = {
        entry["benchmark"]: float(entry["primaryMetric"]["score"])
        for entry in openjdk_data
        if "benchmark" in entry and "primaryMetric" in entry
    }
    rows: list[dict[str, object]] = []
    for entry in ristretto_data:
        name = entry["benchmark"]
        metric = entry["primaryMetric"]
        score = float(metric["score"])
        unit = metric.get("scoreUnit", "")
        ref = ref_by_name.get(name)
        ratio_pct = round((ref / score) * 100.0, 2) if (ref is not None and score > 0) else None
        rows.append({
            "benchmark": name,
            "ristretto_score": score,
            "openjdk_score": ref,
            "unit": unit,
            "pct_of_openjdk": ratio_pct,
        })
    return rows


def to_bencher_bmf(rows: list[dict[str, object]]) -> dict[str, dict[str, dict[str, float]]]:
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    for row in rows:
        short = str(row["benchmark"]).removeprefix("dev.ristretto.bench.")
        bmf[f"jmh/{short}"] = {"latency": {"value": float(row["ristretto_score"])}}
    return bmf


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run Ristretto JMH subsystem benchmarks vs OpenJDK (Java 8-25)")
    parser.add_argument("--jdk", type=Path, required=True)
    parser.add_argument("--java-version", choices=SUPPORTED_LTS, default=None)
    parser.add_argument("--ristretto-java", type=Path, required=True)
    parser.add_argument("--jar", type=Path, default=None)
    parser.add_argument("--pattern", default="dev.ristretto.bench.")
    parser.add_argument("--forks", type=int, default=1)
    parser.add_argument("--warmup", type=int, default=2)
    parser.add_argument("--measure", type=int, default=4)
    parser.add_argument("--heap-mib", type=int, default=512)
    parser.add_argument("--timeout", type=int, default=1800)
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--out-bmf", type=Path, default=None)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    jar = args.jar.resolve() if args.jar else build_jmh_jar(jdk, java_version=java_version)
    out_dir = args.out_json.resolve().parent
    out_dir.mkdir(parents=True, exist_ok=True)
    exe = "java.exe" if os.name == "nt" else "java"

    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    ristretto_raw = out_dir / f"jmh-java{java_version}-ristretto.json"
    openjdk_raw = out_dir / f"jmh-java{java_version}-openjdk.json"
    for label, java_bin, dst in [
        ("ristretto", args.ristretto_java.resolve(), ristretto_raw),
        ("openjdk", jdk / "bin" / exe, openjdk_raw),
    ]:
        cmd = build_jmh_command(
            java_bin=java_bin,
            jar=jar,
            result_json=dst,
            pattern=args.pattern,
            forks=args.forks,
            warmup_iters=args.warmup,
            measure_iters=args.measure,
            heap_mib=args.heap_mib,
            java_version=java_version,
        )
        t0 = time.perf_counter()
        subprocess.run(cmd, env=env, check=True, timeout=args.timeout)
        print(f"[OK] JMH java{java_version} {label} finished in {time.perf_counter() - t0:.1f}s")

    r_data = json.loads(ristretto_raw.read_text(encoding="utf-8"))
    o_data = json.loads(openjdk_raw.read_text(encoding="utf-8"))
    comparison = compare_jmh_results(r_data, o_data)
    args.out_json.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "suite": "jmh",
                "java_version": java_version,
                "results": comparison,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    if args.out_bmf:
        args.out_bmf.parent.mkdir(parents=True, exist_ok=True)
        args.out_bmf.write_text(json.dumps(to_bencher_bmf(comparison), indent=2) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
