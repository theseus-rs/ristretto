#!/usr/bin/env python3
"""Zero-vendor Renaissance Suite (MIT bundle) benchmark harness for Ristretto vs OpenJDK.

Stresses modern JVM features: Streams, lambdas, ForkJoinPool, CompletableFuture, invokedynamic,
concurrent collections, and Scala/Akka workloads across multiple independent JVM forks with
peak RSS capture, per-suite geometric means (% of OpenJDK C2; kept separate from AWFY + SciMark 2.0),
SVG charts, and Markdown reports.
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
import sys
import urllib.request

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
if str(BENCH_ROOT) not in sys.path:
    sys.path.insert(0, str(BENCH_ROOT))

import suite_utils  # noqa: E402

CACHE_DIR = HERE / ".cache"

RENAISSANCE_VERSION = "0.16.0"
RENAISSANCE_URL = (
    f"https://github.com/renaissance-benchmarks/renaissance/releases/download/"
    f"v{RENAISSANCE_VERSION}/renaissance-mit-{RENAISSANCE_VERSION}.jar"
)
# Renaissance 0.16.0 requires Java 11+.
SUPPORTED_LTS = ("11", "17", "21", "25")
SUPPORTED_RUNTIMES = ("ristretto-jit", "openjdk-c2", "openjdk-c1")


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
    "scala-kmeans",
    "scala-doku",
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
    r"======\s+(?P<bench>\S+)\s+\([^)]*\)(?:\s+\[[^\]]*\])?,\s+iteration\s+(?P<iter>\d+)\s+completed\s+\((?P<ms>[0-9.]+)\s+ms\)\s+======"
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


def aggregate_renaissance_records(
    records: list[dict[str, object]],
    *,
    runtimes: list[str] | tuple[str, ...],
    workloads: list[str] | tuple[str, ...],
    baseline_runtime: str = "openjdk-c2",
) -> dict[str, object]:
    """Aggregate multi-fork Renaissance records into per-(workload, runtime) stats and suite geomean."""
    return suite_utils.aggregate_app_suite_records(
        records,
        runtimes=runtimes,
        workloads=workloads,
        baseline_runtime=baseline_runtime,
        value_key="steady_median_ms",
    )


def to_bencher_bmf(records_or_data: list[dict[str, object]] | dict[str, object]) -> dict[str, dict[str, dict[str, float]]]:
    """Export Renaissance median latency measurements (and suite geomean when aggregated) in BMF."""
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    if isinstance(records_or_data, dict):
        groups = records_or_data.get("groups")
        if isinstance(groups, list) and groups:
            for g in groups:
                if g.get("runtime") == "ristretto-jit" and g.get("steady_median_ms") is not None:
                    bmf[f"renaissance/{g['workload']}"] = {"latency": {"value": float(g["steady_median_ms"])}}
        else:
            raw_records = records_or_data.get("records")
            if isinstance(raw_records, list):
                bmf.update(to_bencher_bmf(raw_records))
        summary = records_or_data.get("summary_by_runtime")
        if isinstance(summary, dict):
            r_sum = summary.get("ristretto-jit")
            if isinstance(r_sum, dict) and r_sum.get("suite_geomean_pct") is not None:
                bmf["renaissance/suite_geomean_pct_of_baseline"] = {
                    "throughput": {"value": float(r_sum["suite_geomean_pct"])}
                }
        return bmf

    for rec in records_or_data:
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
    parser.add_argument(
        "--runtimes",
        nargs="+",
        choices=SUPPORTED_RUNTIMES,
        default=["ristretto-jit", "openjdk-c2", "openjdk-c1"],
    )
    parser.add_argument("--baseline", choices=SUPPORTED_RUNTIMES, default="openjdk-c2")
    parser.add_argument("--workloads", nargs="+", choices=DEFAULT_WORKLOADS, default=list(DEFAULT_WORKLOADS))
    parser.add_argument("--repetitions", type=int, default=6)
    parser.add_argument("--repeats", type=int, default=3, help="Independent JVM forks per (workload, runtime)")
    parser.add_argument("--heap-mib", type=int, default=1024)
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--out-bmf", type=Path, default=None)
    parser.add_argument("--graphs-dir", type=Path, default=None)
    parser.add_argument("--out-md", type=Path, default=None)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    jar = args.jar.resolve() if args.jar else ensure_renaissance_jar(CACHE_DIR, sha256=args.sha256)
    raw_dir = args.out_json.resolve().parent / f"renaissance-raw-java{java_version}"
    raw_dir.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    env_info = suite_utils.collect_environment(
        jdk=jdk,
        java_version=java_version,
        heap_mib=args.heap_mib,
        extra={
            "suite_version": RENAISSANCE_VERSION,
            "repetitions": args.repetitions,
            "repeats": args.repeats,
        },
    )

    records: list[dict[str, object]] = []
    failures = 0
    for rep in range(args.repeats):
        for wl in args.workloads:
            for rt in args.runtimes:
                ren_json = raw_dir / f"{wl}-{rt}-rep{rep}.json"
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
                res = suite_utils.execute_process(cmd, timeout=args.timeout, env=env)
                parsed = parse_renaissance_output(f"{res['stdout']}\n{res['stderr']}")
                ok = res["returncode"] == 0 and not res["timed_out"] and bool(parsed["passed"])
                if not ok:
                    failures += 1
                rss_bytes = res["peak_rss_bytes"]
                rss_str = f" rss={float(rss_bytes) / (1024 * 1024):.1f}MiB" if rss_bytes else ""
                records.append({
                    "repeat": rep,
                    "workload": wl,
                    "runtime": rt,
                    "java_version": java_version,
                    "ok": ok,
                    "returncode": res["returncode"],
                    "timed_out": res["timed_out"],
                    "wall_seconds": res["wall_seconds"],
                    "peak_rss_bytes": rss_bytes,
                    **parsed,
                })
                print(
                    f"[{'OK' if ok else 'FAIL'}] rep={rep} renaissance/{wl} "
                    f"(java{java_version}/{rt}) steady={parsed['steady_median_ms']}ms{rss_str}",
                    flush=True,
                )

    agg = aggregate_renaissance_records(
        records,
        runtimes=args.runtimes,
        workloads=args.workloads,
        baseline_runtime=args.baseline,
    )
    payload: dict[str, object] = {
        "schema_version": 1,
        "suite": "renaissance",
        "version": RENAISSANCE_VERSION,
        "java_version": java_version,
        "repetitions": args.repetitions,
        "repeats": args.repeats,
        "heap_mib": args.heap_mib,
        "baseline_runtime": args.baseline,
        "runtimes": list(args.runtimes),
        "workloads": list(args.workloads),
        "environment": env_info,
        "failures": failures,
        "records": records,
        "groups": agg["groups"],
        "summary_by_runtime": agg["summary_by_runtime"],
    }

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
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
        md = render_app_performance_md.build_app_markdown(renaissance=payload, graphs_rel=graphs_rel.replace("\\", "/"))
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(md, encoding="utf-8")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
