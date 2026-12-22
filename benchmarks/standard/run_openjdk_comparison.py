#!/usr/bin/env python3
"""Cross-platform AWFY + SciMark2 comparison harness (Ristretto vs OpenJDK 25).

Pure Python 3.11+ standard library only (Windows, Linux, macOS).
Executes identical Java 8 bytecode (compiled once from SHA-256-verified upstream
AWFY and NIST SciMark 2.0 sources) across:
  - native mode: Ristretto Native JIT, OpenJDK 25 C2 (default), OpenJDK 25 C1
  - wasi mode:   Ristretto WASI (wasm32-wasip3), Ristretto Native Interp, OpenJDK 25 -Xint
  - profile mode: Ristretto Native JIT with --features execution-profile + GC telemetry
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import datetime
import json
import math
import os
from pathlib import Path
import platform
import random
import statistics
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(HERE))

import fetch_and_build  # noqa: E402


@dataclass(frozen=True)
class BenchmarkDef:
    name: str
    suite: str
    category: str
    native_inner: int
    wasi_inner: int
    description: str


BENCHMARKS: tuple[BenchmarkDef, ...] = (
    # AWFY Micro (9)
    BenchmarkDef("Bounce", "awfy", "awfy-micro", 1500, 5, "100 bouncing balls physics loop (arrays, branches, fields)"),
    BenchmarkDef("List", "awfy", "awfy-micro", 1500, 10, "Recursive Tak over singly linked lists (allocation, recursion)"),
    BenchmarkDef("Mandelbrot", "awfy", "awfy-micro", 500, 50, "Mandelbrot fractal inner loop (double arithmetic, bit-packing)"),
    BenchmarkDef("NBody", "awfy", "awfy-micro", 250000, 1, "5-body gravitational N-body simulation (doubles, Math.sqrt, fields)"),
    BenchmarkDef("Permute", "awfy", "awfy-micro", 1000, 5, "Recursive array permutations (recursion, array swaps)"),
    BenchmarkDef("Queens", "awfy", "awfy-micro", 1000, 5, "8-Queens backtracking solver (boolean arrays, recursion)"),
    BenchmarkDef("Sieve", "awfy", "awfy-micro", 3000, 10, "Sieve of Eratosthenes to 5000 (tight boolean array loop)"),
    BenchmarkDef("Storage", "awfy", "awfy-micro", 200, 5, "Recursive object tree allocation (GC nursery & write barriers)"),
    BenchmarkDef("Towers", "awfy", "awfy-micro", 100, 5, "Recursive Towers of Hanoi with disk linked list"),
    # AWFY Macro (5)
    BenchmarkDef("CD", "awfy", "awfy-macro", 100, 10, "Aircraft collision detector (Red-Black tree, 2D/3D vectors, boxing)"),
    BenchmarkDef("DeltaBlue", "awfy", "awfy-macro", 2000, 100, "Incremental constraint solver (polymorphic virtual dispatch, OOP)"),
    BenchmarkDef("Havlak", "awfy", "awfy-macro", 15, 1, "CFG loop finder (Vectors, IdentityDictionary, heavy allocation)"),
    BenchmarkDef("Json", "awfy", "awfy-macro", 10, 1, "Pure-string recursive-descent JSON parser (String ops, allocations)"),
    BenchmarkDef("Richards", "awfy", "awfy-macro", 100, 1, "OS task scheduler simulator (polymorphic tasks, queues, dispatch)"),
    # SciMark 2.0 Numeric (5)
    BenchmarkDef("SciMark_FFT", "scimark2", "scimark2", 512, 4, "1024-point complex radix-2 FFT forward + inverse (trig, double[])"),
    BenchmarkDef("SciMark_SOR", "scimark2", "scimark2", 500, 5, "100x100 Jacobi Successive Over-Relaxation stencil (double[][])"),
    BenchmarkDef("SciMark_MonteCarlo", "scimark2", "scimark2", 1000000, 20000, "Monte Carlo Pi integration (synchronized PRNG, double math)"),
    BenchmarkDef("SciMark_SparseMatMult", "scimark2", "scimark2", 2000, 20, "1000x1000 CSR sparse matrix-vector multiply (indirect indexing)"),
    BenchmarkDef("SciMark_LU", "scimark2", "scimark2", 50, 1, "100x100 dense LU factorization with partial pivoting (double[][])"),
)

BENCHMARK_BY_NAME = {b.name: b for b in BENCHMARKS}
CATEGORIES = ("awfy-micro", "awfy-macro", "scimark2")

NATIVE_RUNTIMES = ("ristretto-jit", "openjdk-c2", "openjdk-c1")
WASI_RUNTIMES = ("ristretto-wasi", "ristretto-int", "openjdk-int")
WASI_JIT_RUNTIMES = ("ristretto-wasi-jit", "ristretto-wasi", "openjdk-c2", "openjdk-c1")


def default_binary(profile: bool = False) -> Path:
    exe = "standard_bench.exe" if os.name == "nt" else "standard_bench"
    if profile:
        return ROOT / "target" / "exec-profile" / "release" / "examples" / exe
    return ROOT / "target" / "release" / "examples" / exe


def default_wasm() -> Path:
    return ROOT / "target" / "wasm32-wasip3" / "release" / "examples" / "standard_bench.wasm"


def default_wasi_jit_wasm() -> Path:
    return ROOT / "target" / "wasm32-wasip3" / "release" / "examples" / "wasm_jit_guest.wasm"


def default_wasi_jit_runner() -> Path:
    return ROOT / "web" / "scripts" / "run-wasi-jit-guest.mjs"


def java_exe(jdk: Path) -> Path:
    return jdk / "bin" / ("java.exe" if os.name == "nt" else "java")


def cpu_model_name() -> str:
    if os.name == "nt":
        try:
            import winreg  # type: ignore[import-not-found]
            with winreg.OpenKey(
                winreg.HKEY_LOCAL_MACHINE,
                r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            ) as key:
                val, _ = winreg.QueryValueEx(key, "ProcessorNameString")
                return str(val).strip()
        except OSError:
            pass
    elif sys.platform == "darwin":
        out = run_version(["sysctl", "-n", "machdep.cpu.brand_string"])
        if out:
            return out
    else:
        try:
            for line in Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="ignore").splitlines():
                if line.lower().startswith("model name"):
                    return line.split(":", 1)[1].strip()
        except OSError:
            pass
    return platform.processor() or platform.machine()


def total_memory_gib() -> float | None:
    if os.name == "nt":
        try:
            import ctypes
            import ctypes.wintypes

            class MEMORYSTATUSEX(ctypes.Structure):
                _fields_ = [
                    ("dwLength", ctypes.wintypes.DWORD),
                    ("dwMemoryLoad", ctypes.wintypes.DWORD),
                    ("ullTotalPhys", ctypes.c_ulonglong),
                    ("ullAvailPhys", ctypes.c_ulonglong),
                    ("ullTotalPageFile", ctypes.c_ulonglong),
                    ("ullAvailPageFile", ctypes.c_ulonglong),
                    ("ullTotalVirtual", ctypes.c_ulonglong),
                    ("ullAvailVirtual", ctypes.c_ulonglong),
                    ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
                ]

            stat = MEMORYSTATUSEX()
            stat.dwLength = ctypes.sizeof(stat)
            if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(stat)):
                return round(stat.ullTotalPhys / (1024 ** 3), 1)
        except Exception:
            return None
    elif sys.platform == "darwin":
        out = run_version(["sysctl", "-n", "hw.memsize"])
        if out and out.isdigit():
            return round(int(out) / (1024 ** 3), 1)
    else:
        try:
            for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
                if line.startswith("MemTotal:"):
                    kib = int(line.split()[1])
                    return round(kib / (1024 ** 2), 1)
        except OSError:
            return None
    return None


def run_version(cmd: list[str]) -> str | None:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15, check=False)
        text = (proc.stdout or proc.stderr or "").strip()
        return text or None
    except OSError:
        return None


def win_peak_rss_bytes(handle: int) -> int | None:
    if os.name != "nt":
        return None
    import ctypes
    import ctypes.wintypes

    class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
        _fields_ = [
            ("cb", ctypes.wintypes.DWORD),
            ("PageFaultCount", ctypes.wintypes.DWORD),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("WorkingSetSize", ctypes.c_size_t),
            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
            ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
            ("PagefileUsage", ctypes.c_size_t),
            ("PeakPagefileUsage", ctypes.c_size_t),
        ]

    pmc = PROCESS_MEMORY_COUNTERS()
    pmc.cb = ctypes.sizeof(pmc)
    psapi = ctypes.WinDLL("psapi")
    ok = psapi.GetProcessMemoryInfo(ctypes.c_void_p(handle), ctypes.byref(pmc), pmc.cb)
    return int(pmc.PeakWorkingSetSize) if ok else None


def win_set_affinity(handle: int, cpus: list[int]) -> bool:
    if os.name != "nt" or not cpus:
        return False
    import ctypes

    mask = 0
    for c in cpus:
        mask |= 1 << c
    kernel32 = ctypes.WinDLL("kernel32")
    return bool(kernel32.SetProcessAffinityMask(ctypes.c_void_p(handle), ctypes.c_size_t(mask)))


def execute_process(
    cmd: list[str],
    timeout: int,
    cpus: list[int] | None = None,
    env_extra: dict[str, str] | None = None,
) -> dict[str, object]:
    """Run a child process and return stdout, stderr, rc, wall_s, and peak_rss_bytes."""
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)

    run_cmd = list(cmd)
    affinity_enforced = False
    if cpus and sys.platform.startswith("linux"):
        run_cmd = ["taskset", "-c", ",".join(str(c) for c in cpus), *run_cmd]
        affinity_enforced = True

    started = time.monotonic()
    peak_rss_bytes: int | None = None

    if os.name == "nt":
        proc = subprocess.Popen(
            run_cmd,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        if cpus:
            affinity_enforced = win_set_affinity(int(proc._handle), cpus)
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
            rc = proc.returncode
            peak_rss_bytes = win_peak_rss_bytes(int(proc._handle))
        except subprocess.TimeoutExpired:
            proc.kill()
            stdout, stderr = proc.communicate()
            return {
                "returncode": -1,
                "timed_out": True,
                "wall_s": round(time.monotonic() - started, 4),
                "peak_rss_bytes": None,
                "affinity_enforced": affinity_enforced,
                "stdout": stdout or "",
                "stderr": stderr or "",
            }
    else:
        proc = subprocess.Popen(
            run_cmd,
            cwd=ROOT,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        stdout_chunks: list[bytes] = []
        stderr_chunks: list[bytes] = []
        try:
            # Wait via wait4 on POSIX so we get exact child ru_maxrss.
            import selectors

            sel = selectors.DefaultSelector()
            assert proc.stdout is not None and proc.stderr is not None
            sel.register(proc.stdout, selectors.EVENT_READ, stdout_chunks)
            sel.register(proc.stderr, selectors.EVENT_READ, stderr_chunks)
            rc = None
            while True:
                remaining = (started + timeout) - time.monotonic()
                if remaining <= 0:
                    raise subprocess.TimeoutExpired(run_cmd, timeout)
                events = sel.select(timeout=min(0.05, remaining))
                for key, _ in events:
                    # Use raw `os.read` on the fd so partial output never blocks past `timeout`.
                    data = os.read(key.fileobj.fileno(), 65536)  # type: ignore[union-attr]
                    if data:
                        key.data.append(data)
                    else:
                        sel.unregister(key.fileobj)
                if rc is None:
                    pid, raw_status, rusage = os.wait4(proc.pid, os.WNOHANG)
                    if pid == proc.pid:
                        if os.WIFEXITED(raw_status):
                            rc = os.WEXITSTATUS(raw_status)
                        elif os.WIFSIGNALED(raw_status):
                            rc = -os.WTERMSIG(raw_status)
                        else:
                            rc = 1
                        proc.returncode = rc
                        # macOS reports ru_maxrss in bytes, Linux in KiB.
                        peak_rss_bytes = (
                            int(rusage.ru_maxrss)
                            if sys.platform == "darwin"
                            else int(rusage.ru_maxrss) * 1024
                        )
                if rc is not None and not sel.get_map():
                    break
            sel.close()
            stdout = b"".join(stdout_chunks).decode("utf-8", errors="replace")
            stderr = b"".join(stderr_chunks).decode("utf-8", errors="replace")
        except subprocess.TimeoutExpired:
            proc.kill()
            try:
                os.wait4(proc.pid, 0)
            except ChildProcessError:
                pass
            return {
                "returncode": -1,
                "timed_out": True,
                "wall_s": round(time.monotonic() - started, 4),
                "peak_rss_bytes": None,
                "affinity_enforced": affinity_enforced,
                "stdout": b"".join(stdout_chunks).decode("utf-8", errors="replace"),
                "stderr": b"".join(stderr_chunks).decode("utf-8", errors="replace"),
            }

    return {
        "returncode": rc,
        "timed_out": False,
        "wall_s": round(time.monotonic() - started, 4),
        "peak_rss_bytes": peak_rss_bytes,
        "affinity_enforced": affinity_enforced,
        "stdout": stdout,
        "stderr": stderr,
    }


def build_command(
    runtime: str,
    bench: BenchmarkDef,
    inner: int,
    warmup: int,
    measured: int,
    jdk: Path,
    classes: Path,
    heap_mib: int,
    workers: int,
    cpus: list[int] | None,
    ristretto_bin: Path,
    wasm_path: Path | None,
    wasmtime_bin: Path | None,
    wasm_jdk: Path | None = None,
    wasi_jit_wasm: Path | None = None,
    node_bin: Path | None = None,
    wasi_jit_runner: Path | None = None,
) -> list[str]:
    driver_args = ["StandardBenchDriver", bench.name, str(warmup), str(measured), str(inner)]
    if runtime == "ristretto-jit":
        return [str(ristretto_bin), str(jdk), str(classes), str(heap_mib), str(workers), "jit", *driver_args]
    if runtime == "ristretto-int":
        return [str(ristretto_bin), str(jdk), str(classes), str(heap_mib), str(workers), "int", *driver_args]
    if runtime == "ristretto-wasi-jit":
        assert wasi_jit_wasm is not None and node_bin is not None
        runner_script = wasi_jit_runner or default_wasi_jit_runner()
        guest_jdk = wasm_jdk or jdk
        return [
            str(node_bin),
            str(runner_script),
            "--wasm",
            str(wasi_jit_wasm),
            "--dir",
            f"{guest_jdk}:/jdk",
            "--dir",
            f"{classes}:/classes",
            "--",
            "--java-home",
            "/jdk",
            "--class-path",
            "/classes",
            "--heap-mib",
            str(heap_mib),
            "--main-class",
            driver_args[0],
            "--",
            *driver_args[1:],
        ]
    if runtime == "ristretto-wasi":
        assert wasm_path is not None and wasmtime_bin is not None
        guest_jdk = wasm_jdk or jdk
        return [
            str(wasmtime_bin),
            "run",
            "-W",
            "max-wasm-stack=8388608",
            "-W",
            "component-model-async",
            "-S",
            "p3",
            "-S",
            "http",
            "--dir",
            f"{guest_jdk}::/jdk",
            "--dir",
            f"{classes}::/classes",
            str(wasm_path),
            "/jdk",
            "/classes",
            str(heap_mib),
            "0",
            "int",
            *driver_args,
        ]
    java_flags = [
        str(java_exe(jdk)),
        f"-Xms{heap_mib}m",
        f"-Xmx{heap_mib}m",
    ]
    if cpus:
        java_flags.append(f"-XX:ActiveProcessorCount={len(cpus)}")
    if runtime == "openjdk-c2":
        pass  # Default HotSpot tiered C2 + G1GC
    elif runtime == "openjdk-c1":
        java_flags.append("-XX:TieredStopAtLevel=1")
    elif runtime == "openjdk-int":
        java_flags.append("-Xint")
    else:
        raise ValueError(f"Unknown runtime: {runtime}")
    return [*java_flags, "-cp", str(classes), *driver_args]


def parse_run_stdout(stdout: str) -> dict[str, object]:
    iters: list[dict[str, object]] = []
    summary = None
    ristretto_gc = None
    ristretto_gc_telemetry = None
    execution_interval = None
    execution_full = None

    for line in stdout.splitlines():
        if line.startswith("BENCH_ITER "):
            iters.append(json.loads(line[len("BENCH_ITER "):]))
        elif line.startswith("BENCH_SUMMARY "):
            summary = json.loads(line[len("BENCH_SUMMARY "):])
        elif line.startswith("RISTRETTO_GC "):
            ristretto_gc = json.loads(line[len("RISTRETTO_GC "):])
        elif line.startswith("RISTRETTO_GC_TELEMETRY "):
            ristretto_gc_telemetry = json.loads(line[len("RISTRETTO_GC_TELEMETRY "):])
        elif line.startswith("RISTRETTO_EXECUTION_INTERVAL "):
            execution_interval = json.loads(line[len("RISTRETTO_EXECUTION_INTERVAL "):])
        elif line.startswith("RISTRETTO_EXECUTION "):
            execution_full = json.loads(line[len("RISTRETTO_EXECUTION "):])

    return {
        "iterations": iters,
        "summary": summary,
        "ristretto_gc": ristretto_gc,
        "ristretto_gc_telemetry": ristretto_gc_telemetry,
        "execution_interval": execution_interval,
        "execution_full": execution_full,
    }


def geomean(values: list[float]) -> float | None:
    pos = [v for v in values if v is not None and v > 0]
    if not pos:
        return None
    return math.exp(sum(math.log(v) for v in pos) / len(pos))


def percentile(sorted_vals: list[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    idx = (len(sorted_vals) - 1) * p
    lo = int(math.floor(idx))
    hi = min(len(sorted_vals) - 1, lo + 1)
    frac = idx - lo
    return sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac


def aggregate_records(
    records: list[dict[str, object]],
    baseline_runtime: str,
    runtimes: tuple[str, ...],
    selected_benchmarks: list[BenchmarkDef],
) -> dict[str, object]:
    """Aggregate per-fork runs into per-(benchmark, runtime) summaries & geomeans."""
    by_key: dict[tuple[str, str], list[dict[str, object]]] = {}
    for rec in records:
        if rec.get("status") != "ok":
            continue
        key = (str(rec["benchmark"]), str(rec["runtime"]))
        by_key.setdefault(key, []).append(rec)

    groups: list[dict[str, object]] = []
    # First pass: compute steady-state stats per (benchmark, runtime).
    stats_lookup: dict[tuple[str, str], dict[str, object]] = {}
    for bench in selected_benchmarks:
        for rt in runtimes:
            runs = by_key.get((bench.name, rt), [])
            if not runs:
                continue
            fork_medians_us: list[float] = []
            fork_first_iter_us: list[float] = []
            fork_mflops: list[float] = []
            fork_rss_mib: list[float] = []
            fork_gcs: list[int] = []
            all_measured_us: list[float] = []
            # Per-iteration curves across forks (take median at each iteration index).
            curve_by_iter: dict[int, list[float]] = {}

            for r in runs:
                iters = r["iterations"]  # type: ignore[index]
                measured_us = [
                    float(it["elapsed_ns"]) / 1_000.0
                    for it in iters
                    if it["phase"] == "measured"
                ]
                if measured_us:
                    fork_medians_us.append(statistics.median(measured_us))
                    all_measured_us.extend(measured_us)
                if iters:
                    fork_first_iter_us.append(float(iters[0]["elapsed_ns"]) / 1_000.0)
                measured_mflops = [
                    float(it["mflops"])
                    for it in iters
                    if it["phase"] == "measured" and it.get("mflops") is not None
                ]
                if measured_mflops:
                    fork_mflops.append(statistics.median(measured_mflops))
                for it in iters:
                    idx_i = int(it["iteration"])
                    curve_by_iter.setdefault(idx_i, []).append(float(it["elapsed_ns"]) / 1_000.0)
                if r.get("peak_rss_bytes"):
                    fork_rss_mib.append(float(r["peak_rss_bytes"]) / (1024.0 * 1024.0))
                gc_info = r.get("ristretto_gc")
                if isinstance(gc_info, dict) and "collections_completed" in gc_info:
                    fork_gcs.append(int(gc_info["collections_completed"]))

            sorted_all = sorted(all_measured_us)
            median_us = statistics.median(fork_medians_us)
            mean_us = statistics.fmean(all_measured_us)
            stdev_us = statistics.stdev(all_measured_us) if len(all_measured_us) > 1 else 0.0
            cv = (stdev_us / mean_us) if mean_us > 0 else 0.0
            curve_medians_us = [
                round(statistics.median(curve_by_iter[i]), 3)
                for i in sorted(curve_by_iter)
            ]
            # Warmup ratio: first iteration time / steady-state median.
            first_iter_us = statistics.median(fork_first_iter_us) if fork_first_iter_us else median_us
            # Iteration where curve first reaches within 1.15x of steady-state median.
            steady_iter = next(
                (i + 1 for i, v in enumerate(curve_medians_us) if v <= median_us * 1.15),
                len(curve_medians_us),
            )

            entry = {
                "benchmark": bench.name,
                "suite": bench.suite,
                "category": bench.category,
                "runtime": rt,
                "inner": runs[0]["inner"],
                "forks": len(runs),
                "steady_median_us": round(median_us, 3),
                "steady_mean_us": round(mean_us, 3),
                "steady_min_us": round(sorted_all[0], 3),
                "steady_p95_us": round(percentile(sorted_all, 0.95), 3),
                "steady_max_us": round(sorted_all[-1], 3),
                "steady_cv": round(cv, 4),
                "first_iter_us": round(first_iter_us, 3),
                "warmup_steady_iter": steady_iter,
                "curve_median_us": curve_medians_us,
                "mflops_median": round(statistics.median(fork_mflops), 2) if fork_mflops else None,
                "peak_rss_mib": round(statistics.median(fork_rss_mib), 2) if fork_rss_mib else None,
                "gc_collections": int(statistics.median(fork_gcs)) if fork_gcs else None,
                "pct_of_baseline": None,
                "slowdown_vs_baseline": None,
            }
            stats_lookup[(bench.name, rt)] = entry
            groups.append(entry)

    # Second pass: compute % of baseline (baseline_time / runtime_time * 100; higher is better).
    for entry in groups:
        b_entry = stats_lookup.get((str(entry["benchmark"]), baseline_runtime))
        if b_entry and b_entry["steady_median_us"] and entry["steady_median_us"]:
            base_us = float(b_entry["steady_median_us"])
            cur_us = float(entry["steady_median_us"])
            entry["pct_of_baseline"] = round(100.0 * base_us / cur_us, 2)
            entry["slowdown_vs_baseline"] = round(cur_us / base_us, 3)

    # Third pass: category & overall geometric means per runtime.
    summary_by_runtime: dict[str, dict[str, object]] = {}
    for rt in runtimes:
        cat_pcts: dict[str, list[float]] = {c: [] for c in CATEGORIES}
        all_pcts: list[float] = []
        rss_vals: list[float] = []
        for bench in selected_benchmarks:
            e = stats_lookup.get((bench.name, rt))
            if not e:
                continue
            pct = e.get("pct_of_baseline")
            if isinstance(pct, (int, float)):
                cat_pcts[bench.category].append(float(pct))
                all_pcts.append(float(pct))
            rss = e.get("peak_rss_mib")
            if isinstance(rss, (int, float)):
                rss_vals.append(float(rss))
        cat_gm = {c: (round(v, 2) if (v := geomean(vals)) is not None else None) for c, vals in cat_pcts.items()}
        overall_gm = geomean(all_pcts)
        summary_by_runtime[rt] = {
            "category_geomean_pct": cat_gm,
            "overall_geomean_pct": round(overall_gm, 2) if overall_gm is not None else None,
            "min_benchmark_pct": round(min(all_pcts), 2) if all_pcts else None,
            "max_benchmark_pct": round(max(all_pcts), 2) if all_pcts else None,
            "benchmarks_at_or_above_50pct": sum(1 for p in all_pcts if p >= 50.0),
            "benchmarks_at_or_above_35pct": sum(1 for p in all_pcts if p >= 35.0),
            "benchmarks_measured": len(all_pcts),
            "median_peak_rss_mib": round(statistics.median(rss_vals), 2) if rss_vals else None,
        }

    return {
        "groups": groups,
        "summary_by_runtime": summary_by_runtime,
    }


def run_profile_mode(
    args: argparse.Namespace,
    selected: list[BenchmarkDef],
    build_manifest: dict[str, object],
    env_info: dict[str, object],
) -> dict[str, object]:
    classes = Path(str(build_manifest["classes_dir"]))
    prof_bin = args.profile_binary
    if not prof_bin.is_file():
        raise FileNotFoundError(
            f"Execution-profile binary not found at {prof_bin}. "
            "Build with: cargo build --release --locked -p ristretto_vm "
            "--features execution-profile --target-dir target/exec-profile --example standard_bench"
        )

    bench_profiles: list[dict[str, object]] = []
    for bench in selected:
        inner = bench.native_inner
        cmd = build_command(
            "ristretto-jit",
            bench,
            inner,
            args.warmup,
            args.measured,
            args.jdk,
            classes,
            args.heap_mib,
            args.workers,
            args.cpus,
            prof_bin,
            None,
            None,
        )
        print(f"[profile] {bench.name} (inner={inner}) ...", flush=True)
        res = execute_process(
            cmd,
            timeout=args.timeout,
            cpus=args.cpus,
            env_extra={"RISTRETTO_GC_TELEMETRY": "1"},
        )
        parsed = parse_run_stdout(str(res["stdout"]))
        interval = parsed.get("execution_interval")
        methods = interval.get("methods", []) if isinstance(interval, dict) else []

        # Summarize method telemetry: compiled vs interpreted, rejected, top hot methods, total compile time.
        compiled_methods = 0
        rejected_methods: list[dict[str, object]] = []
        total_compile_ns = 0
        total_code_bytes = 0
        total_interp_entries = 0
        total_compiled_entries = 0
        total_compiled_backedges = 0
        total_intrinsic_entries = 0
        hot_interpreted: list[dict[str, object]] = []
        hot_compiled: list[dict[str, object]] = []
        rejection_reasons: dict[str, int] = {}

        for m in methods:
            if m.get("compilation_successes", 0) > 0:
                compiled_methods += 1
            total_compile_ns += int(m.get("compilation_ns", 0))
            total_code_bytes += int(m.get("generated_code_bytes", 0))
            ie = int(m.get("interpreter_entries", 0))
            ce = int(m.get("compiled_entries", 0))
            cb = int(m.get("compiled_backedges", 0))
            ine = int(m.get("intrinsic_entries", 0))
            total_interp_entries += ie
            total_compiled_entries += ce
            total_compiled_backedges += cb
            total_intrinsic_entries += ine

            reason = m.get("rejection_reason")
            if reason:
                rejection_reasons[reason] = rejection_reasons.get(reason, 0) + 1
                if ie > 0:
                    rejected_methods.append({
                        "class": m.get("class"),
                        "name": m.get("name"),
                        "descriptor": m.get("descriptor"),
                        "rejection_reason": reason,
                        "rejected_bytecode": m.get("rejected_bytecode"),
                        "interpreter_entries": ie,
                    })

            if ie >= 50 and ce == 0:
                hot_interpreted.append({
                    "class": m.get("class"),
                    "name": m.get("name"),
                    "descriptor": m.get("descriptor"),
                    "interpreter_entries": ie,
                    "compilation_state": m.get("compilation_state"),
                    "rejection_reason": reason,
                    "rejected_bytecode": m.get("rejected_bytecode"),
                })
            if ce > 0 or cb > 0:
                hot_compiled.append({
                    "class": m.get("class"),
                    "name": m.get("name"),
                    "descriptor": m.get("descriptor"),
                    "compiled_entries": ce,
                    "compiled_backedges": cb,
                    "interpreter_entries": ie,
                    "compilation_ns": int(m.get("compilation_ns", 0)),
                    "generated_code_bytes": int(m.get("generated_code_bytes", 0)),
                })

        rejected_methods.sort(key=lambda x: int(x["interpreter_entries"]), reverse=True)
        hot_interpreted.sort(key=lambda x: int(x["interpreter_entries"]), reverse=True)
        hot_compiled.sort(
            key=lambda x: int(x["compiled_entries"]) + int(x["compiled_backedges"]),
            reverse=True,
        )

        bench_profiles.append({
            "benchmark": bench.name,
            "suite": bench.suite,
            "category": bench.category,
            "inner": inner,
            "status": "ok" if res["returncode"] == 0 else "failed",
            "wall_s": res["wall_s"],
            "total_methods_seen": len(methods),
            "compiled_methods": compiled_methods,
            "total_compile_ms": round(total_compile_ns / 1_000_000.0, 2),
            "total_code_bytes": total_code_bytes,
            "total_interp_entries": total_interp_entries,
            "total_compiled_entries": total_compiled_entries,
            "total_compiled_backedges": total_compiled_backedges,
            "total_intrinsic_entries": total_intrinsic_entries,
            "rejection_reasons": rejection_reasons,
            "top_rejected_methods": rejected_methods[:15],
            "top_hot_interpreted": hot_interpreted[:15],
            "top_hot_compiled": hot_compiled[:15],
            "ristretto_gc": parsed.get("ristretto_gc"),
            "ristretto_gc_telemetry": parsed.get("ristretto_gc_telemetry"),
        })

    return {
        "schema_version": 1,
        "mode": "profile",
        "environment": env_info,
        "build_manifest": build_manifest,
        "benchmarks": bench_profiles,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Run AWFY + SciMark2 comparison against OpenJDK 25")
    parser.add_argument("--mode", choices=("native", "wasi", "wasi-jit", "profile"), required=True)
    parser.add_argument("--jdk", type=Path, required=True, help="Path to OpenJDK 25 home")
    parser.add_argument("--wasm-jdk", type=Path, default=None, help="Linux/POSIX OpenJDK 25 home for WASI guest (required when host is Windows)")
    parser.add_argument("--ristretto", type=Path, default=default_binary(False))
    parser.add_argument("--profile-binary", type=Path, default=default_binary(True))
    parser.add_argument("--wasm", type=Path, default=default_wasm())
    parser.add_argument("--wasi-jit-wasm", type=Path, default=default_wasi_jit_wasm())
    parser.add_argument("--wasi-jit-runner", type=Path, default=default_wasi_jit_runner())
    parser.add_argument("--node", type=Path, default=Path("node"))
    parser.add_argument("--wasmtime", type=Path, default=None)
    parser.add_argument("--benchmarks", nargs="+", choices=list(BENCHMARK_BY_NAME.keys()), default=None)
    parser.add_argument("--cpus", nargs="+", type=int, default=None)
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--heap-mib", type=int, default=256)
    parser.add_argument("--warmup", type=int, default=None)
    parser.add_argument("--measured", type=int, default=None)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--raw-dir", type=Path, default=None)
    parser.add_argument("--out-json", type=Path, required=True)
    parser.add_argument("--graphs-dir", type=Path, default=None)
    args = parser.parse_args()

    if args.warmup is None:
        args.warmup = 10 if args.mode in ("native", "profile") else (5 if args.mode == "wasi-jit" else 2)
    if args.measured is None:
        args.measured = 10 if args.mode in ("native", "profile") else 5

    args.jdk = args.jdk.resolve()
    selected = [BENCHMARK_BY_NAME[b] for b in args.benchmarks] if args.benchmarks else list(BENCHMARKS)

    build_manifest = fetch_and_build.build_classes(args.jdk)
    classes = Path(str(build_manifest["classes_dir"]))

    env_info = {
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "os": f"{platform.system()}-{platform.release()}-{platform.machine()}",
        "platform": platform.platform(),
        "python": platform.python_version(),
        "cpu": cpu_model_name(),
        "logical_cpus": os.cpu_count(),
        "memory_gib": total_memory_gib(),
        "rustc": run_version(["rustc", "--version"]),
        "java": run_version([str(java_exe(args.jdk)), "-version"]),
        "wasmtime": run_version([str(args.wasmtime), "--version"]) if args.wasmtime else None,
        "cpus": args.cpus,
        "workers": args.workers,
        "heap_mib": args.heap_mib,
        "warmup_iters": args.warmup,
        "measured_iters": args.measured,
        "repeats": args.repeats,
        "seed": args.seed,
        "classes_sha256": build_manifest["classes_sha256"],
    }

    if args.mode == "profile":
        result = run_profile_mode(args, selected, build_manifest, env_info)
        args.out_json.parent.mkdir(parents=True, exist_ok=True)
        args.out_json.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        print(f"Wrote profile telemetry to {args.out_json}")
        return 0

    if args.mode == "native":
        runtimes = NATIVE_RUNTIMES
        baseline_rt = "openjdk-c2"
        if not args.ristretto.is_file():
            raise FileNotFoundError(f"Ristretto binary not found: {args.ristretto}")
    elif args.mode == "wasi-jit":
        runtimes = WASI_JIT_RUNTIMES
        baseline_rt = "openjdk-c2"
        if not args.wasi_jit_wasm.is_file():
            raise FileNotFoundError(f"WASI JIT guest module not found: {args.wasi_jit_wasm}")
        if not args.wasi_jit_runner.is_file():
            raise FileNotFoundError(f"WASI JIT runner script not found: {args.wasi_jit_runner}")
        if not args.wasm.is_file():
            raise FileNotFoundError(f"WASI module not found: {args.wasm}")
        if not args.wasmtime or not args.wasmtime.is_file():
            raise FileNotFoundError(f"Wasmtime binary not found: {args.wasmtime}")
    else:
        runtimes = WASI_RUNTIMES
        baseline_rt = "openjdk-int"
        if not args.ristretto.is_file():
            raise FileNotFoundError(f"Ristretto binary not found: {args.ristretto}")
        if not args.wasm.is_file():
            raise FileNotFoundError(f"WASI module not found: {args.wasm}")
        if not args.wasmtime or not args.wasmtime.is_file():
            raise FileNotFoundError(f"Wasmtime binary not found: {args.wasmtime}")

    raw_dir = args.raw_dir or (ROOT / "target" / f"standard-bench-{args.mode}")
    raw_dir.mkdir(parents=True, exist_ok=True)
    raw_jsonl = raw_dir / "raw.jsonl"

    # Build deterministic interleaved fork schedule.
    rng = random.Random(args.seed)
    jobs: list[tuple[int, BenchmarkDef, str]] = []
    for rep in range(args.repeats):
        round_jobs = [(rep, b, rt) for b in selected for rt in runtimes]
        rng.shuffle(round_jobs)
        jobs.extend(round_jobs)

    records: list[dict[str, object]] = []
    failures: list[dict[str, object]] = []
    affinity_any = False
    total_jobs = len(jobs)

    with raw_jsonl.open("w", encoding="utf-8") as log_f:
        for idx_j, (rep, bench, rt) in enumerate(jobs, start=1):
            inner = bench.native_inner if args.mode in ("native", "wasi-jit") else bench.wasi_inner
            cmd = build_command(
                rt,
                bench,
                inner,
                args.warmup,
                args.measured,
                args.jdk,
                classes,
                args.heap_mib,
                args.workers,
                args.cpus,
                args.ristretto,
                args.wasm if args.mode in ("wasi", "wasi-jit") else None,
                args.wasmtime if args.mode in ("wasi", "wasi-jit") else None,
                args.wasm_jdk.resolve() if args.wasm_jdk else None,
                args.wasi_jit_wasm if args.mode == "wasi-jit" else None,
                args.node if args.mode == "wasi-jit" else None,
                args.wasi_jit_runner if args.mode == "wasi-jit" else None,
            )
            res = execute_process(cmd, timeout=args.timeout, cpus=args.cpus)
            if res["affinity_enforced"]:
                affinity_any = True
            parsed = parse_run_stdout(str(res["stdout"]))
            summary = parsed["summary"]
            ok = (
                res["returncode"] == 0
                and not res["timed_out"]
                and isinstance(summary, dict)
                and summary.get("verified") is True
                and len(parsed["iterations"]) == args.warmup + args.measured  # type: ignore[arg-type]
            )
            rec = {
                "repeat": rep,
                "benchmark": bench.name,
                "suite": bench.suite,
                "category": bench.category,
                "runtime": rt,
                "inner": inner,
                "status": "ok" if ok else "failed",
                "returncode": res["returncode"],
                "timed_out": res["timed_out"],
                "wall_s": res["wall_s"],
                "peak_rss_bytes": res["peak_rss_bytes"],
                "iterations": parsed["iterations"],
                "summary": summary,
                "ristretto_gc": parsed["ristretto_gc"],
                "stderr": str(res["stderr"])[:1000] if not ok else "",
            }
            records.append(rec)
            log_f.write(json.dumps(rec) + "\n")
            log_f.flush()

            if ok:
                measured_us = [
                    float(it["elapsed_ns"]) / 1_000.0
                    for it in parsed["iterations"]  # type: ignore[union-attr]
                    if it["phase"] == "measured"
                ]
                med_ms = statistics.median(measured_us) / 1000.0
                rss_s = f"{float(res['peak_rss_bytes']) / (1024*1024):.1f} MiB" if res["peak_rss_bytes"] else "n/a"
                print(
                    f"[{idx_j:3d}/{total_jobs}] rep={rep} {bench.name:21s} {rt:15s} "
                    f"med={med_ms:8.2f} ms  rss={rss_s}",
                    flush=True,
                )
            else:
                failures.append({
                    "repeat": rep,
                    "benchmark": bench.name,
                    "runtime": rt,
                    "returncode": res["returncode"],
                    "timed_out": res["timed_out"],
                    "stderr": str(res["stderr"])[:500],
                })
                print(
                    f"[{idx_j:3d}/{total_jobs}] FAIL rep={rep} {bench.name:21s} {rt:15s} "
                    f"rc={res['returncode']} timeout={res['timed_out']} err={str(res['stderr']).strip()[:160]}",
                    flush=True,
                )

    env_info["cpu_affinity_enforced"] = affinity_any
    classes_sha_after = fetch_and_build.sha256_tree(classes, ".class")
    agg = aggregate_records(records, baseline_rt, runtimes, selected)

    consolidated = {
        "schema_version": 1,
        "mode": args.mode,
        "baseline_runtime": baseline_rt,
        "runtimes": list(runtimes),
        "benchmarks": [
            {
                "name": b.name,
                "suite": b.suite,
                "category": b.category,
                "inner": b.native_inner if args.mode == "native" else b.wasi_inner,
                "description": b.description,
            }
            for b in selected
        ],
        "environment": env_info,
        "build_manifest": build_manifest,
        "integrity": {
            "total_runs": total_jobs,
            "passed_runs": total_jobs - len(failures),
            "failed_runs": len(failures),
            "inputs_unchanged": classes_sha_after == build_manifest["classes_sha256"],
            "schedule_complete": len(records) == total_jobs,
        },
        "failures": failures,
        "groups": agg["groups"],
        "summary_by_runtime": agg["summary_by_runtime"],
    }

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps(consolidated, indent=2) + "\n", encoding="utf-8")
    print(f"\nWrote consolidated results to {args.out_json} (passed={total_jobs - len(failures)}/{total_jobs})")

    if args.graphs_dir:
        import plot_openjdk_comparison  # noqa: E402

        prefix = "wasi_" if args.mode == "wasi" else ""
        plot_openjdk_comparison.render_all(consolidated, args.graphs_dir, prefix=prefix)
        print(f"Wrote SVG charts to {args.graphs_dir}")

    return 0 if not failures else 1


if __name__ == "__main__":
    raise SystemExit(main())
