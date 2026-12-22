#!/usr/bin/env python3
"""Shared stdlib-only measurement, peak RSS, environment, and aggregation helpers
for Ristretto's application (DaCapo, Renaissance) and subsystem (JMH) benchmark suites.

Uses Python 3.11+ standard library only (cross-platform: Linux, macOS, Windows).
"""
from __future__ import annotations

import datetime
import math
import os
from pathlib import Path
import platform
import statistics
import subprocess
import sys
import time


def geomean(values: list[float]) -> float | None:
    """Return the geometric mean of positive finite values, or None if empty."""
    pos = [float(v) for v in values if v is not None and math.isfinite(float(v)) and float(v) > 0.0]
    if not pos:
        return None
    return math.exp(sum(math.log(v) for v in pos) / len(pos))


def run_version(cmd: list[str]) -> str | None:
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=15, check=False)
        text = (proc.stdout or proc.stderr or "").strip()
        return text or None
    except OSError:
        return None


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


def collect_environment(
    *,
    jdk: Path,
    java_version: str,
    heap_mib: int,
    extra: dict[str, object] | None = None,
) -> dict[str, object]:
    exe = "java.exe" if os.name == "nt" else "java"
    env: dict[str, object] = {
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "os": f"{platform.system()}-{platform.release()}-{platform.machine()}",
        "platform": platform.platform(),
        "python": platform.python_version(),
        "cpu": cpu_model_name(),
        "logical_cpus": os.cpu_count(),
        "memory_gib": total_memory_gib(),
        "java_version": java_version,
        "java": run_version([str(jdk / "bin" / exe), "-version"]),
        "heap_mib": heap_mib,
    }
    if extra:
        env.update(extra)
    return env


def _win_peak_rss_bytes(handle: int) -> int | None:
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


def execute_process(
    cmd: list[str],
    *,
    timeout: int,
    env: dict[str, str] | None = None,
    cwd: Path | None = None,
) -> dict[str, object]:
    """Run a child process and return returncode, timed_out, wall_seconds, peak_rss_bytes, stdout, stderr."""
    started = time.monotonic()
    peak_rss_bytes: int | None = None

    if os.name == "nt":
        proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            stdout, stderr = proc.communicate(timeout=timeout)
            rc = proc.returncode
            peak_rss_bytes = _win_peak_rss_bytes(int(proc._handle))
        except subprocess.TimeoutExpired:
            proc.kill()
            stdout, stderr = proc.communicate()
            return {
                "returncode": -1,
                "timed_out": True,
                "wall_seconds": round(time.monotonic() - started, 3),
                "peak_rss_bytes": None,
                "stdout": stdout or "",
                "stderr": stderr or "",
            }
    else:
        import selectors

        proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        stdout_chunks: list[bytes] = []
        stderr_chunks: list[bytes] = []
        try:
            sel = selectors.DefaultSelector()
            assert proc.stdout is not None and proc.stderr is not None
            sel.register(proc.stdout, selectors.EVENT_READ, stdout_chunks)
            sel.register(proc.stderr, selectors.EVENT_READ, stderr_chunks)
            rc = None
            while True:
                remaining = (started + timeout) - time.monotonic()
                if remaining <= 0:
                    raise subprocess.TimeoutExpired(cmd, timeout)
                events = sel.select(timeout=min(0.05, remaining))
                for key, _ in events:
                    # Use raw `os.read` on the fd so partial pipe output returns immediately
                    # instead of blocking until 64 KiB or EOF (which would bypass `timeout`).
                    chunk = os.read(key.fileobj.fileno(), 65536)  # type: ignore[union-attr]
                    if chunk:
                        key.data.append(chunk)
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
            proc.returncode = -1
            if proc.stdout is not None:
                proc.stdout.close()
            if proc.stderr is not None:
                proc.stderr.close()
            sel.close()
            return {
                "returncode": -1,
                "timed_out": True,
                "wall_seconds": round(time.monotonic() - started, 3),
                "peak_rss_bytes": None,
                "stdout": b"".join(stdout_chunks).decode("utf-8", errors="replace"),
                "stderr": b"".join(stderr_chunks).decode("utf-8", errors="replace"),
            }

    return {
        "returncode": rc,
        "timed_out": False,
        "wall_seconds": round(time.monotonic() - started, 3),
        "peak_rss_bytes": peak_rss_bytes,
        "stdout": stdout,
        "stderr": stderr,
    }


def aggregate_app_suite_records(
    records: list[dict[str, object]],
    *,
    runtimes: list[str] | tuple[str, ...],
    workloads: list[str] | tuple[str, ...],
    baseline_runtime: str = "openjdk-c2",
    value_key: str = "median_ms",
) -> dict[str, object]:
    """Aggregate multi-fork application benchmark records into per-(workload, runtime)
    groups and per-runtime suite geometric means (% of baseline; higher is better).

    Each suite's geometric mean is computed strictly over workloads in this suite that
    succeeded on both the target runtime and the baseline runtime, with explicit
    `workloads_measured` / `workloads_total` tracking.
    """
    by_key: dict[tuple[str, str], list[dict[str, object]]] = {}
    for rec in records:
        if not rec.get("ok"):
            continue
        val = rec.get(value_key)
        if val is None:
            continue
        key = (str(rec["workload"]), str(rec["runtime"]))
        by_key.setdefault(key, []).append(rec)

    groups: list[dict[str, object]] = []
    stats_lookup: dict[tuple[str, str], dict[str, object]] = {}

    for wl in workloads:
        for rt in runtimes:
            runs = by_key.get((wl, rt), [])
            if not runs:
                continue
            fork_vals = [float(r[value_key]) for r in runs if r.get(value_key) is not None]
            if not fork_vals:
                continue
            fork_rss_mib = [
                float(r["peak_rss_bytes"]) / (1024.0 * 1024.0)
                for r in runs
                if isinstance(r.get("peak_rss_bytes"), (int, float)) and float(r["peak_rss_bytes"]) > 0
            ]
            median_ms = statistics.median(fork_vals)
            mean_ms = statistics.fmean(fork_vals)
            stdev_ms = statistics.stdev(fork_vals) if len(fork_vals) > 1 else 0.0
            cv = (stdev_ms / mean_ms) if mean_ms > 0 else 0.0

            entry: dict[str, object] = {
                "workload": wl,
                "runtime": rt,
                "forks": len(fork_vals),
                "steady_median_ms": round(median_ms, 3),
                "steady_mean_ms": round(mean_ms, 3),
                "steady_min_ms": round(min(fork_vals), 3),
                "steady_max_ms": round(max(fork_vals), 3),
                "steady_cv": round(cv, 4),
                "peak_rss_mib": round(statistics.median(fork_rss_mib), 2) if fork_rss_mib else None,
                "pct_of_baseline": None,
                "slowdown_vs_baseline": None,
            }
            stats_lookup[(wl, rt)] = entry
            groups.append(entry)

    # Compute % of baseline (baseline_ms / runtime_ms * 100; higher is better).
    for entry in groups:
        base = stats_lookup.get((str(entry["workload"]), baseline_runtime))
        if base and base["steady_median_ms"] and entry["steady_median_ms"]:
            base_ms = float(base["steady_median_ms"])
            cur_ms = float(entry["steady_median_ms"])
            if cur_ms > 0 and base_ms > 0:
                entry["pct_of_baseline"] = round(100.0 * base_ms / cur_ms, 2)
                entry["slowdown_vs_baseline"] = round(cur_ms / base_ms, 3)

    summary_by_runtime: dict[str, dict[str, object]] = {}
    for rt in runtimes:
        pcts: list[float] = []
        rss_vals: list[float] = []
        passed_count = 0
        for wl in workloads:
            e = stats_lookup.get((wl, rt))
            if not e:
                continue
            passed_count += 1
            pct = e.get("pct_of_baseline")
            if isinstance(pct, (int, float)):
                pcts.append(float(pct))
            rss = e.get("peak_rss_mib")
            if isinstance(rss, (int, float)):
                rss_vals.append(float(rss))
        gm = geomean(pcts)
        summary_by_runtime[rt] = {
            "suite_geomean_pct": round(gm, 2) if gm is not None else None,
            "min_workload_pct": round(min(pcts), 2) if pcts else None,
            "max_workload_pct": round(max(pcts), 2) if pcts else None,
            "workloads_measured": len(pcts),
            "workloads_passed": passed_count,
            "workloads_total": len(workloads),
            "median_peak_rss_mib": round(statistics.median(rss_vals), 2) if rss_vals else None,
        }

    return {
        "groups": groups,
        "summary_by_runtime": summary_by_runtime,
    }
