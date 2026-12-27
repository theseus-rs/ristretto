#!/usr/bin/env python3
"""Zero-vendor OpenJDK jcstress (Java Concurrency Stress) harness for Ristretto.

Exercises Java Memory Model litmus tests (volatiles, StoreLoad/Dekker, IRIW, VarHandle access
modes, final-field safe publication, word tearing, and lock elision) across all supported Java LTS
releases (8, 11, 17, 21, 25) on x86_64 and aarch64.
Pure Python 3.11+ standard library only.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import time

HERE = Path(__file__).resolve().parent
CACHE_DIR = HERE / ".cache"

SUPPORTED_LTS = ("8", "11", "17", "21", "25")

# Curated high-signal jcstress litmus family regex presets targeting JIT/GC/JMM boundaries.
PRESET_FILTERS: dict[str, str] = {
    "core-jmm": (
        r"org\.openjdk\.jcstress\.tests\.(volatiles|dekker|iriw|finals|tearing|locks|fences)\."
    ),
    "varhandles": r"org\.openjdk\.jcstress\.tests\.varhandles\.",
    "atomics": r"org\.openjdk\.jcstress\.tests\.atomics\.",
    "locks": r"org\.openjdk\.jcstress\.tests\.locks\.",
    "all-smoke": (
        r"org\.openjdk\.jcstress\.tests\.(volatiles\.Dekker|volatiles\.IRIW|"
        r"finals\.PlainInit|tearing\.arrays|locks\.mutex|varhandles\.arrays\.volatiles)"
    ),
}

# Java 8 does not include java.lang.invoke.VarHandle (introduced in Java 9).
PRESET_FILTERS_JDK8: dict[str, str] = {
    **PRESET_FILTERS,
    "all-smoke": (
        r"org\.openjdk\.jcstress\.tests\.(volatiles\.Dekker|volatiles\.IRIW|"
        r"finals\.PlainInit|tearing\.arrays|locks\.mutex)"
    ),
}

JCSTRESS_REPO_URL = "https://github.com/openjdk/jcstress.git"

# Match jcstress console summary counters (e.g. "PASSED: 120", "FAILED: 1", "ERROR: 0").
SUMMARY_RE = re.compile(
    r"\b(?P<kind>PASSED|FAILED|ERROR|SOFT_ERROR|FORBIDDEN|ACCEPTABLE_INTERESTING)\b\s*[:=]\s*(?P<count>\d+)"
)
STATUS_LINE_RE = re.compile(
    r"^\s*\[\s*(?P<status>OK|FAILED|ERROR)\s*\]\s+(?P<name>\S+)",
    re.MULTILINE,
)


def detect_java_version(jdk_home: Path) -> str:
    """Detect major LTS version (`8`, `11`, `17`, `21`, `25`) from `<jdk>/release`."""
    release_file = jdk_home / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"


def resolve_preset_filter(preset: str, java_version: str) -> str:
    """Return the jcstress `-t` regex for `(preset, java_version)`."""
    if java_version == "8":
        if preset == "varhandles":
            raise ValueError("Preset 'varhandles' requires Java 11+ (VarHandle was added in Java 9)")
        return PRESET_FILTERS_JDK8[preset]
    return PRESET_FILTERS[preset]


def parse_jcstress_output(stdout: str) -> dict[str, object]:
    """Extract test counts and failing/forbidden test names from jcstress output."""
    counts: dict[str, int] = {
        "passed": 0,
        "failed": 0,
        "error": 0,
        "forbidden": 0,
    }
    for m in SUMMARY_RE.finditer(stdout):
        kind = m.group("kind").lower()
        val = int(m.group("count"))
        if kind in counts:
            counts[kind] = max(counts[kind], val)
        elif kind == "soft_error":
            counts["error"] += val

    failed_tests: list[str] = []
    passed_lines = 0
    for m in STATUS_LINE_RE.finditer(stdout):
        status = m.group("status")
        name = m.group("name")
        if status == "OK":
            passed_lines += 1
        else:
            failed_tests.append(f"{status}:{name}")
            if status == "FAILED":
                counts["failed"] = max(counts["failed"], len(failed_tests))
            else:
                counts["error"] = max(counts["error"], 1)

    if counts["passed"] == 0 and passed_lines > 0:
        counts["passed"] = passed_lines

    return {
        "counts": counts,
        "failed_tests": failed_tests,
        "has_violations": counts["failed"] > 0 or counts["error"] > 0 or counts["forbidden"] > 0,
    }


def build_jcstress_command(
    *,
    host_java: Path,
    ristretto_java: Path,
    jcstress_jar: Path,
    test_filter: str,
    mode: str,
    jvm_args: list[str],
    results_dir: Path,
    cpus: int | None = None,
) -> list[str]:
    """Build jcstress command using `host_java` as driver and `ristretto_java` as target JVM."""
    cmd = [
        str(host_java),
        "-jar",
        str(jcstress_jar),
        "-t",
        test_filter,
        "-m",
        mode,
        "-r",
        str(results_dir),
        "-jvm",
        str(ristretto_java),
    ]
    if cpus is not None and cpus > 0:
        cmd.extend(["-c", str(cpus)])
    for arg in jvm_args:
        cmd.extend(["-jvmArgs", arg])
    return cmd


def ensure_jcstress_jar(cache_dir: Path, host_jdk: Path) -> Path:
    """Clone and build `jcstress-tests-all` uber-jar into gitignored `cache_dir`."""
    repo_dir = cache_dir / "jcstress"
    jar_path = repo_dir / "tests-all" / "target" / "jcstress.jar"
    if jar_path.is_file():
        return jar_path
    cache_dir.mkdir(parents=True, exist_ok=True)
    if not repo_dir.exists():
        subprocess.run(
            ["git", "clone", "--depth", "1", JCSTRESS_REPO_URL, str(repo_dir)],
            check=True,
        )
    env = dict(os.environ)
    env["JAVA_HOME"] = str(host_jdk)
    subprocess.run(
        ["mvn", "-B", "clean", "install", "-pl", "tests-all", "-am", "-DskipTests"],
        cwd=repo_dir,
        env=env,
        check=True,
    )
    if not jar_path.is_file():
        raise FileNotFoundError(f"Expected jcstress jar at {jar_path}")
    return jar_path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run OpenJDK jcstress litmus suite on Ristretto")
    parser.add_argument("--jdk", type=Path, required=True, help="Host OpenJDK home (driver + build)")
    parser.add_argument(
        "--target-jdk",
        type=Path,
        default=None,
        help="Optional target JDK home for Ristretto (defaults to --jdk)",
    )
    parser.add_argument(
        "--java-version",
        choices=SUPPORTED_LTS,
        default=None,
        help="Target Java LTS version for Ristretto (auto-detected from --target-jdk/--jdk if omitted)",
    )
    parser.add_argument("--ristretto-java", type=Path, required=True, help="Path to Ristretto java binary")
    parser.add_argument("--jar", type=Path, default=None, help="Prebuilt jcstress-tests-all jar")
    parser.add_argument("--preset", choices=sorted(PRESET_FILTERS.keys()), default="all-smoke")
    parser.add_argument("--filter", type=str, default=None, help="Explicit jcstress -t regex override")
    parser.add_argument("--mode", choices=("sanity", "quick", "default", "tough", "stress"), default="quick")
    parser.add_argument("--jvm-arg", action="append", default=[], help="Extra JVM flag passed to Ristretto")
    parser.add_argument("--cpus", type=int, default=None)
    parser.add_argument("--timeout", type=int, default=1800)
    parser.add_argument("--out-json", type=Path, required=True)
    args = parser.parse_args(argv)

    exe = "java.exe" if os.name == "nt" else "java"
    host_jdk = args.jdk.resolve()
    target_jdk = args.target_jdk.resolve() if args.target_jdk else host_jdk
    java_version = args.java_version or detect_java_version(target_jdk)

    host_java = host_jdk / "bin" / exe
    jar = args.jar.resolve() if args.jar else ensure_jcstress_jar(CACHE_DIR, host_jdk)
    test_filter = args.filter or resolve_preset_filter(args.preset, java_version)
    results_dir = args.out_json.resolve().parent / f"jcstress-results-java{java_version}"
    results_dir.mkdir(parents=True, exist_ok=True)

    cmd = build_jcstress_command(
        host_java=host_java,
        ristretto_java=args.ristretto_java.resolve(),
        jcstress_jar=jar,
        test_filter=test_filter,
        mode=args.mode,
        jvm_args=args.jvm_arg,
        results_dir=results_dir,
        cpus=args.cpus,
    )
    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(target_jdk)

    t0 = time.perf_counter()
    proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=args.timeout)
    wall_s = round(time.perf_counter() - t0, 3)
    parsed = parse_jcstress_output(proc.stdout + "\n" + proc.stderr)
    ok = proc.returncode == 0 and not parsed["has_violations"]

    report = {
        "schema_version": 1,
        "suite": "jcstress",
        "java_version": java_version,
        "arch": platform.machine(),
        "os": platform.system(),
        "preset": args.preset,
        "filter": test_filter,
        "mode": args.mode,
        "ok": ok,
        "returncode": proc.returncode,
        "wall_seconds": wall_s,
        **parsed,
    }
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"jcstress [java{java_version}/{args.preset}/{args.mode}] ok={ok} counts={parsed['counts']} ({wall_s}s)")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
