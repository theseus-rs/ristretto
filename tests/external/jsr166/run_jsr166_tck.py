#!/usr/bin/env python3
"""Zero-vendor JSR-166 (`java.util.concurrent`) TCK runner for Ristretto across Java LTS 8-25.

Downloads pinned JUnit 4 + Hamcrest jars (SHA-256 verified) and the matching OpenJDK LTS
`java/util/concurrent/tck` sources into a gitignored `.cache/` directory, compiles them once per
LTS release, and executes the TCK suite on Ristretto (`int` and/or `jit` engines).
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

HERE = Path(__file__).resolve().parent
CACHE_DIR = HERE / ".cache"

JUNIT4_URL = "https://repo1.maven.org/maven2/junit/junit/4.13.2/junit-4.13.2.jar"
JUNIT4_SHA256 = "8e495b634469d64fb8acfa3495a065cbacc8a0fff55ce1e31007be4c16dc57d3"

HAMCREST_URL = "https://repo1.maven.org/maven2/org/hamcrest/hamcrest-core/1.3/hamcrest-core-1.3.jar"
HAMCREST_SHA256 = "66fdef91e9739348df7a096aa384a5685f4e875584cce89386a7a47251c4d8e9"

OPENJDK_LTS_SPECS: dict[str, dict[str, object]] = {
    "8": {
        "repo": "https://github.com/openjdk/jdk8u.git",
        "tck_path": "jdk/test/java/util/concurrent/tck",
        "modular": False,
    },
    "11": {
        "repo": "https://github.com/openjdk/jdk11u.git",
        "tck_path": "test/jdk/java/util/concurrent/tck",
        "modular": True,
    },
    "17": {
        "repo": "https://github.com/openjdk/jdk17u.git",
        "tck_path": "test/jdk/java/util/concurrent/tck",
        "modular": True,
    },
    "21": {
        "repo": "https://github.com/openjdk/jdk21u.git",
        "tck_path": "test/jdk/java/util/concurrent/tck",
        "modular": True,
    },
    "25": {
        "repo": "https://github.com/openjdk/jdk25u.git",
        "tck_path": "test/jdk/java/util/concurrent/tck",
        "modular": True,
    },
}

SUPPORTED_LTS = tuple(OPENJDK_LTS_SPECS.keys())

JUNIT_OK_RE = re.compile(r"OK\s*\((\d+)\s+tests?\)")
JUNIT_FAIL_RE = re.compile(r"Tests run:\s*(\d+),\s*Failures:\s*(\d+)")


def detect_java_version(jdk_home: Path) -> str:
    release_file = jdk_home / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in OPENJDK_LTS_SPECS:
            return m.group(1)
    return "25"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        while chunk := fh.read(65536):
            h.update(chunk)
    return h.hexdigest().lower()


def download_verified(url: str, dest: Path, expected_sha256: str) -> Path:
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.is_file() and sha256_file(dest) == expected_sha256:
        return dest
    tmp = dest.with_suffix(dest.suffix + ".tmp")
    req = urllib.request.Request(url, headers={"User-Agent": "ristretto-jsr166-harness/1.0"})
    with urllib.request.urlopen(req, timeout=120) as resp, tmp.open("wb") as out:
        shutil.copyfileobj(resp, out)
    actual = sha256_file(tmp)
    if actual != expected_sha256:
        tmp.unlink(missing_ok=True)
        raise RuntimeError(f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {actual}")
    tmp.replace(dest)
    return dest


def parse_junit_output(output: str) -> dict[str, int]:
    """Parse standard `org.junit.runner.JUnitCore` summary output."""
    m_ok = JUNIT_OK_RE.search(output)
    if m_ok:
        return {"tests_run": int(m_ok.group(1)), "failures": 0}
    m_fail = JUNIT_FAIL_RE.search(output)
    if m_fail:
        return {"tests_run": int(m_fail.group(1)), "failures": int(m_fail.group(2))}
    return {"tests_run": 0, "failures": 0}


def build_tck_command(
    *,
    java_bin: Path,
    classpath: list[Path],
    engine: str,
    test_class: str,
    loops: int,
    short_delay_ms: int,
    java_version: str = "25",
) -> list[str]:
    sep = ";" if os.name == "nt" else ":"
    modular = bool(OPENJDK_LTS_SPECS[java_version]["modular"])
    cmd = [str(java_bin)]
    if engine == "int":
        cmd.append("-Xint")
    cmd.extend([
        f"-Djsr166.runsPerTest={loops}",
        f"-Djsr166.delay.factor={max(1.0, short_delay_ms / 10.0):.1f}",
    ])
    if modular:
        cmd.extend([
            "--add-opens",
            "java.base/java.util.concurrent=ALL-UNNAMED",
            "--add-opens",
            "java.base/java.util.concurrent.locks=ALL-UNNAMED",
            "--add-opens",
            "java.base/java.lang=ALL-UNNAMED",
        ])
    cmd.extend([
        "-cp",
        sep.join(str(p) for p in classpath),
        "org.junit.runner.JUnitCore",
        test_class,
    ])
    return cmd


def ensure_tck_classes(cache_dir: Path, jdk: Path, java_version: str = "25") -> tuple[Path, list[Path]]:
    spec = OPENJDK_LTS_SPECS[java_version]
    repo_url = str(spec["repo"])
    tck_rel = str(spec["tck_path"])
    modular = bool(spec["modular"])

    junit_jar = download_verified(JUNIT4_URL, cache_dir / "junit-4.13.2.jar", JUNIT4_SHA256)
    hamcrest_jar = download_verified(HAMCREST_URL, cache_dir / "hamcrest-core-1.3.jar", HAMCREST_SHA256)
    jdk_src = cache_dir / f"jdk{java_version}u-tck"
    tck_src = jdk_src / Path(tck_rel)
    if not tck_src.is_dir():
        cache_dir.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["git", "clone", "--depth", "1", "--filter=blob:none", "--sparse", repo_url, str(jdk_src)],
            check=True,
        )
        subprocess.run(
            ["git", "sparse-checkout", "set", tck_rel],
            cwd=jdk_src,
            check=True,
        )

    classes_dir = cache_dir / f"tck_classes_java{java_version}"
    marker = classes_dir / ".compiled"
    if not marker.is_file():
        classes_dir.mkdir(parents=True, exist_ok=True)
        sources = sorted(str(p) for p in tck_src.glob("*.java"))
        javac = jdk / "bin" / ("javac.exe" if os.name == "nt" else "javac")
        sep = ";" if os.name == "nt" else ":"
        argfile = cache_dir / f"tck_sources_java{java_version}.args"
        argfile.write_text("\n".join(sources) + "\n", encoding="utf-8")
        javac_cmd = [str(javac)]
        if modular:
            javac_cmd.extend(["--add-exports", "java.base/jdk.internal.misc=ALL-UNNAMED"])
        javac_cmd.extend([
            "-cp",
            f"{junit_jar}{sep}{hamcrest_jar}",
            "-d",
            str(classes_dir),
            f"@{argfile}",
        ])
        subprocess.run(javac_cmd, check=True)
        marker.write_text("ok\n", encoding="utf-8")
    return classes_dir, [classes_dir, junit_jar, hamcrest_jar]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run OpenJDK JSR-166 TCK on Ristretto (Java 8/11/17/21/25)")
    parser.add_argument("--jdk", type=Path, required=True, help="Host OpenJDK home for javac")
    parser.add_argument(
        "--java-version",
        choices=SUPPORTED_LTS,
        default=None,
        help="Target Java LTS version (auto-detected from --jdk/release if omitted)",
    )
    parser.add_argument("--ristretto-java", type=Path, required=True, help="Ristretto java binary")
    parser.add_argument("--engines", nargs="+", choices=("int", "jit"), default=["jit"])
    parser.add_argument("--test-class", default="JSR166TestCase")
    parser.add_argument("--loops", type=int, default=1)
    parser.add_argument("--short-delay-ms", type=int, default=20)
    parser.add_argument("--timeout", type=int, default=1800)
    parser.add_argument("--out-json", type=Path, required=True)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    _, classpath = ensure_tck_classes(CACHE_DIR, jdk, java_version=java_version)

    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    records = []
    failures = 0
    for engine in args.engines:
        cmd = build_tck_command(
            java_bin=args.ristretto_java.resolve(),
            classpath=classpath,
            engine=engine,
            test_class=args.test_class,
            loops=args.loops,
            short_delay_ms=args.short_delay_ms,
            java_version=java_version,
        )
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=args.timeout)
        wall_s = round(time.perf_counter() - t0, 3)
        parsed = parse_junit_output(proc.stdout + "\n" + proc.stderr)
        ok = proc.returncode == 0 and parsed["failures"] == 0 and parsed["tests_run"] > 0
        if not ok:
            failures += 1
        records.append({
            "engine": engine,
            "java_version": java_version,
            "ok": ok,
            "returncode": proc.returncode,
            "wall_seconds": wall_s,
            **parsed,
            "tail": (proc.stdout + "\n" + proc.stderr)[-2000:],
        })
        print(f"[{'OK' if ok else 'FAIL'}] JSR-166 TCK (java{java_version}/{engine}) {parsed} ({wall_s}s)")

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "suite": "jsr166-tck",
                "java_version": java_version,
                "failures": failures,
                "records": records,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
