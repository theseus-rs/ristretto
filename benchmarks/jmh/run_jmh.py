#!/usr/bin/env python3
"""Build and run Ristretto's JMH subsystem benchmark suite against OpenJDK across Java LTS 8-25.

Covers (gated by LTS profile):
- Java 8+:  MethodHandle/SwitchPoint/Reflection/Streams/BigInteger/Regex/String
- Java 11+: + VarHandle, NIO/Crypto/HTTP Client & Server
- Java 17+: + Vector API SIMD (`jdk.incubator.vector`)
- Java 21+: + Virtual Threads & Concurrency
- Java 25:  + Finalized Foreign Function & Memory (FFM) API

Reports per-subsystem category geometric means only (never pooling across Java LTS versions or
into the AWFY + SciMark 2.0 compute geomean).
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
if str(BENCH_ROOT) not in sys.path:
    sys.path.insert(0, str(BENCH_ROOT))

import suite_utils  # noqa: E402

SUPPORTED_LTS = ("8", "11", "17", "21", "25")

JMH_CLASS_TO_CATEGORY: dict[str, str] = {
    "RuntimePrimitivesBench": "runtime-primitives",
    "VarHandleBench": "varhandle",
    "IoCryptoHttpBench": "io-crypto-http",
    "VectorApiBench": "vector-api",
    "ConcurrencyVirtualThreadsBench": "concurrency-vthreads",
    "FfiAndMemoryBench": "ffm-memory",
}


def detect_java_version(jdk: Path) -> str:
    release_file = jdk / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"


def classify_jmh_benchmark(fqn: str) -> tuple[str, str, str]:
    """Return `(category, class_name, method_name)` for a JMH benchmark FQN."""
    short = fqn.removeprefix("dev.ristretto.bench.")
    parts = short.rsplit(".", 1)
    if len(parts) == 2:
        cls_name, method_name = parts[0].split(".")[-1], parts[1]
    else:
        cls_name, method_name = "Other", parts[0]
    category = JMH_CLASS_TO_CATEGORY.get(cls_name, cls_name.lower())
    return category, cls_name, method_name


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
    extra_jvm_args: list[str] | None = None,
) -> list[str]:
    major = int(java_version)
    jvm_flags = [
        f"-Xms{heap_mib}m",
        f"-Xmx{heap_mib}m",
    ]
    if extra_jvm_args:
        jvm_flags.extend(extra_jvm_args)
    if major >= 17:
        jvm_flags.extend(["--add-modules", "jdk.incubator.vector"])
    if major >= 21:
        jvm_flags.append("--enable-native-access=ALL-UNNAMED")
    cmd = [str(java_bin), *jvm_flags]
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
    if forks > 0:
        # JMH defaults forked child JVMs to `$JAVA_HOME/bin/java` unless `-jvm` is passed
        # explicitly; forward both `-jvm` and `-jvmArgs` so forks actually benchmark `java_bin`.
        cmd.extend(["-jvm", str(java_bin), "-jvmArgs", " ".join(jvm_flags)])
    return cmd


def compare_jmh_results(
    ristretto_data: list[dict],
    openjdk_data: list[dict],
    openjdk_c1_data: list[dict] | None = None,
) -> list[dict[str, object]]:
    """Pair JMH benchmark scores (AverageTime: lower is better), classify by subsystem,
    and compute % of OpenJDK C2 (and optional C1)."""
    ref_by_name = {
        entry["benchmark"]: float(entry["primaryMetric"]["score"])
        for entry in openjdk_data
        if "benchmark" in entry and "primaryMetric" in entry
    }
    c1_by_name = (
        {
            entry["benchmark"]: float(entry["primaryMetric"]["score"])
            for entry in openjdk_c1_data
            if "benchmark" in entry and "primaryMetric" in entry
        }
        if openjdk_c1_data
        else {}
    )
    rows: list[dict[str, object]] = []
    for entry in ristretto_data:
        name = entry["benchmark"]
        category, cls_name, method_name = classify_jmh_benchmark(name)
        metric = entry["primaryMetric"]
        score = float(metric["score"])
        unit = metric.get("scoreUnit", "")
        ref = ref_by_name.get(name)
        ratio_pct = round((ref / score) * 100.0, 2) if (ref is not None and score > 0) else None
        row: dict[str, object] = {
            "benchmark": name,
            "category": category,
            "class": cls_name,
            "method": method_name,
            "ristretto_score": score,
            "openjdk_score": ref,
            "unit": unit,
            "pct_of_openjdk": ratio_pct,
        }
        if openjdk_c1_data is not None:
            c1_score = c1_by_name.get(name)
            row["openjdk_c1_score"] = c1_score
            row["c1_pct_of_openjdk"] = (
                round((ref / c1_score) * 100.0, 2) if (ref is not None and c1_score and c1_score > 0) else None
            )
        rows.append(row)
    return rows


def summarize_jmh_categories(rows: list[dict[str, object]]) -> dict[str, dict[str, object]]:
    """Compute per-subsystem category geometric means (deliberately no cross-version pooled overall geomean)."""
    by_cat: dict[str, list[dict[str, object]]] = {}
    for row in rows:
        cat = str(row.get("category") or classify_jmh_benchmark(str(row.get("benchmark", "")))[0])
        by_cat.setdefault(cat, []).append(row)

    summary: dict[str, dict[str, object]] = {}
    for cat, cat_rows in by_cat.items():
        pcts = [float(r["pct_of_openjdk"]) for r in cat_rows if isinstance(r.get("pct_of_openjdk"), (int, float))]
        c1_pcts = [
            float(r["c1_pct_of_openjdk"]) for r in cat_rows if isinstance(r.get("c1_pct_of_openjdk"), (int, float))
        ]
        gm = suite_utils.geomean(pcts)
        entry: dict[str, object] = {
            "geomean_pct": round(gm, 2) if gm is not None else None,
            "min_pct": round(min(pcts), 2) if pcts else None,
            "max_pct": round(max(pcts), 2) if pcts else None,
            "benchmarks_measured": len(pcts),
            "benchmarks_total": len(cat_rows),
        }
        if c1_pcts:
            c1_gm = suite_utils.geomean(c1_pcts)
            entry["c1_geomean_pct"] = round(c1_gm, 2) if c1_gm is not None else None
        summary[cat] = entry
    return summary


def to_bencher_bmf(rows_or_data: list[dict[str, object]] | dict[str, object]) -> dict[str, dict[str, dict[str, float]]]:
    """Export JMH benchmark latencies (and per-category geomeans when given full JSON payload) in BMF."""
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    if isinstance(rows_or_data, dict):
        rows = rows_or_data.get("results")
        if isinstance(rows, list):
            bmf.update(to_bencher_bmf(rows))
        cat_sum = rows_or_data.get("category_summary")
        if isinstance(cat_sum, dict):
            for cat, stats in cat_sum.items():
                if isinstance(stats, dict) and stats.get("geomean_pct") is not None:
                    bmf[f"jmh/{cat}/geomean_pct_of_openjdk"] = {
                        "throughput": {"value": float(stats["geomean_pct"])}
                    }
        return bmf

    for row in rows_or_data:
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
    parser.add_argument("--include-c1", action="store_true", help="Also measure OpenJDK C1 (-XX:TieredStopAtLevel=1)")
    parser.add_argument("--timeout", type=int, default=1800)
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--out-bmf", type=Path, default=None)
    parser.add_argument("--graphs-dir", type=Path, default=None)
    parser.add_argument("--out-md", type=Path, default=None)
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

    env_info = suite_utils.collect_environment(
        jdk=jdk,
        java_version=java_version,
        heap_mib=args.heap_mib,
        extra={
            "forks": args.forks,
            "warmup_iters": args.warmup,
            "measure_iters": args.measure,
        },
    )

    ristretto_raw = out_dir / f"jmh-java{java_version}-ristretto.json"
    openjdk_raw = out_dir / f"jmh-java{java_version}-openjdk.json"
    openjdk_c1_raw = out_dir / f"jmh-java{java_version}-openjdk-c1.json"

    runs: list[tuple[str, Path, Path, list[str] | None]] = [
        ("ristretto", args.ristretto_java.resolve(), ristretto_raw, None),
        ("openjdk", jdk / "bin" / exe, openjdk_raw, None),
    ]
    if args.include_c1:
        runs.append(("openjdk-c1", jdk / "bin" / exe, openjdk_c1_raw, ["-XX:TieredStopAtLevel=1"]))

    for label, java_bin, dst, extra_flags in runs:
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
            extra_jvm_args=extra_flags,
        )
        t0 = time.perf_counter()
        subprocess.run(cmd, env=env, check=True, timeout=args.timeout)
        print(f"[OK] JMH java{java_version} {label} finished in {time.perf_counter() - t0:.1f}s", flush=True)

    r_data = json.loads(ristretto_raw.read_text(encoding="utf-8"))
    o_data = json.loads(openjdk_raw.read_text(encoding="utf-8"))
    c1_data = json.loads(openjdk_c1_raw.read_text(encoding="utf-8")) if args.include_c1 else None
    comparison = compare_jmh_results(r_data, o_data, openjdk_c1_data=c1_data)
    category_summary = summarize_jmh_categories(comparison)

    payload: dict[str, object] = {
        "schema_version": 1,
        "suite": "jmh",
        "java_version": java_version,
        "heap_mib": args.heap_mib,
        "forks": args.forks,
        "warmup_iters": args.warmup,
        "measure_iters": args.measure,
        "environment": env_info,
        "results": comparison,
        "category_summary": category_summary,
    }
    args.out_json.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    if args.out_bmf:
        args.out_bmf.parent.mkdir(parents=True, exist_ok=True)
        args.out_bmf.write_text(json.dumps(to_bencher_bmf(payload), indent=2) + "\n", encoding="utf-8")
    if args.graphs_dir:
        import plot_app_suites  # noqa: E402

        plot_app_suites.render_suite_charts(payload, args.graphs_dir)
    if args.out_md:
        import render_app_performance_md  # noqa: E402

        graphs_rel = (
            os.path.relpath(args.graphs_dir.resolve(), args.out_md.resolve().parent)
            if args.graphs_dir
            else "results/graphs"
        )
        md = render_app_performance_md.build_app_markdown(jmh=payload, graphs_rel=graphs_rel.replace("\\", "/"))
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(md, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
