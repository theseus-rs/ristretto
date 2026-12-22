#!/usr/bin/env python3
"""Zero-vendor DaCapo 23.11 Chopin application benchmark harness for Ristretto vs OpenJDK.

Downloads pinned DaCapo Chopin distribution into a gitignored `.cache/` directory, runs selected
real-world Java applications across multiple independent JVM forks with peak RSS capture, computes
per-suite geometric means (% of OpenJDK C2; kept separate from AWFY + SciMark 2.0), and emits
structured JSON, optional Bencher Metric Format (BMF) JSON, SVG charts, and Markdown reports.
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
import zipfile

HERE = Path(__file__).resolve().parent
BENCH_ROOT = HERE.parent
if str(BENCH_ROOT) not in sys.path:
    sys.path.insert(0, str(BENCH_ROOT))

import suite_utils  # noqa: E402

CACHE_DIR = HERE / ".cache"

DACAPO_VERSION = "23.11-MR2-chopin"
DACAPO_URL = (
    f"https://download.dacapobench.org/chopin/dacapo-{DACAPO_VERSION}.zip"
)
# DaCapo 23.11 Chopin requires Java 11+.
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
    is_zip = url.lower().endswith(".zip")
    tmp = cache_dir / (f"dacapo-{DACAPO_VERSION}.zip.tmp" if is_zip else f"dacapo-{DACAPO_VERSION}.jar.tmp")
    req = urllib.request.Request(url, headers={"User-Agent": "ristretto-dacapo-harness/1.0"})
    with urllib.request.urlopen(req, timeout=600) as resp, tmp.open("wb") as out:
        shutil.copyfileobj(resp, out)
    if sha256:
        h = hashlib.sha256()
        with tmp.open("rb") as fh:
            for chunk in iter(lambda: fh.read(1024 * 1024), b""):
                h.update(chunk)
        actual = h.hexdigest().lower()
        if actual != sha256.lower():
            tmp.unlink(missing_ok=True)
            raise RuntimeError(f"SHA-256 mismatch for DaCapo archive: expected {sha256}, got {actual}")
    if is_zip:
        # DaCapo 23.11 Chopin ships as a .zip containing both the launcher jar and sibling
        # `dacapo-23.11-MR2-chopin/` data directory required at runtime.
        with zipfile.ZipFile(tmp) as zf:
            zf.extractall(cache_dir)
        tmp.unlink(missing_ok=True)
        if not dest.is_file():
            found = sorted(cache_dir.rglob("dacapo-*.jar"))
            if not found:
                raise FileNotFoundError(f"No dacapo-*.jar found after extracting {url} into {cache_dir}")
            return found[0]
        return dest
    tmp.replace(dest)
    return dest


def aggregate_dacapo_records(
    records: list[dict[str, object]],
    *,
    runtimes: list[str] | tuple[str, ...],
    workloads: list[str] | tuple[str, ...],
    baseline_runtime: str = "openjdk-c2",
) -> dict[str, object]:
    """Aggregate multi-fork DaCapo records into per-(workload, runtime) stats and suite geomean."""
    return suite_utils.aggregate_app_suite_records(
        records,
        runtimes=runtimes,
        workloads=workloads,
        baseline_runtime=baseline_runtime,
        value_key="median_ms",
    )


def to_bencher_bmf(records_or_data: list[dict[str, object]] | dict[str, object]) -> dict[str, dict[str, dict[str, float]]]:
    """Export DaCapo median latency measurements (and suite geomean when aggregated) in BMF."""
    bmf: dict[str, dict[str, dict[str, float]]] = {}
    if isinstance(records_or_data, dict):
        groups = records_or_data.get("groups")
        if isinstance(groups, list) and groups:
            for g in groups:
                if g.get("runtime") == "ristretto-jit" and g.get("steady_median_ms") is not None:
                    bmf[f"dacapo/{g['workload']}"] = {"latency": {"value": float(g["steady_median_ms"])}}
        else:
            raw_records = records_or_data.get("records")
            if isinstance(raw_records, list):
                bmf.update(to_bencher_bmf(raw_records))
        summary = records_or_data.get("summary_by_runtime")
        if isinstance(summary, dict):
            r_sum = summary.get("ristretto-jit")
            if isinstance(r_sum, dict) and r_sum.get("suite_geomean_pct") is not None:
                bmf["dacapo/suite_geomean_pct_of_baseline"] = {
                    "throughput": {"value": float(r_sum["suite_geomean_pct"])}
                }
        return bmf

    for rec in records_or_data:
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
    parser.add_argument(
        "--runtimes",
        nargs="+",
        choices=SUPPORTED_RUNTIMES,
        default=["ristretto-jit", "openjdk-c2", "openjdk-c1"],
    )
    parser.add_argument("--baseline", choices=SUPPORTED_RUNTIMES, default="openjdk-c2")
    parser.add_argument("--workloads", nargs="+", choices=ALL_WORKLOADS, default=list(DEFAULT_WORKLOADS))
    parser.add_argument("--size", choices=("small", "default", "large"), default="default")
    parser.add_argument("--iterations", type=int, default=5)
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
    jar = args.jar.resolve() if args.jar else ensure_dacapo_jar(CACHE_DIR, sha256=args.sha256)
    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    env_info = suite_utils.collect_environment(
        jdk=jdk,
        java_version=java_version,
        heap_mib=args.heap_mib,
        extra={
            "suite_version": DACAPO_VERSION,
            "size": args.size,
            "iterations": args.iterations,
            "repeats": args.repeats,
        },
    )

    records: list[dict[str, object]] = []
    failures = 0
    for rep in range(args.repeats):
        for wl in args.workloads:
            for rt in args.runtimes:
                scratch = CACHE_DIR / "scratch" / f"java{java_version}-{wl}-{rt}-rep{rep}"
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
                res = suite_utils.execute_process(cmd, timeout=args.timeout, env=env)
                parsed = parse_dacapo_output(f"{res['stdout']}\n{res['stderr']}")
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
                    f"[{'OK' if ok else 'FAIL'}] rep={rep} dacapo/{wl} "
                    f"(java{java_version}/{rt}) median={parsed['median_ms']}ms{rss_str}",
                    flush=True,
                )

    agg = aggregate_dacapo_records(
        records,
        runtimes=args.runtimes,
        workloads=args.workloads,
        baseline_runtime=args.baseline,
    )
    payload: dict[str, object] = {
        "schema_version": 1,
        "suite": "dacapo",
        "version": DACAPO_VERSION,
        "java_version": java_version,
        "size": args.size,
        "iterations": args.iterations,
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
        md = render_app_performance_md.build_app_markdown(dacapo=payload, graphs_rel=graphs_rel.replace("\\", "/"))
        args.out_md.parent.mkdir(parents=True, exist_ok=True)
        args.out_md.write_text(md, encoding="utf-8")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
