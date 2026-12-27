#!/usr/bin/env python3
"""Run real-world OSS Maven/JUnit test suites *executed on Ristretto's JVM* across Java LTS 8-25.

Unlike `compiler-nightly.yml` (which tests `ristretto_javac` while running tests on OpenJDK),
this harness forks Surefire test JVMs onto Ristretto's `java` binary (`jit` and/or `int`) with
`JAVA_VERSION` and `JAVA_HOME` pinned to the target LTS release and aggregates Surefire XML counts.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import time
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
PROJECTS_FILE = HERE / "projects.json"
CACHE_DIR = HERE / ".cache"

SUPPORTED_LTS = ("8", "11", "17", "21", "25")


def detect_java_version(jdk_home: Path) -> str:
    release_file = jdk_home / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"


def load_projects(path: Path = PROJECTS_FILE) -> list[dict]:
    return list(json.loads(path.read_text(encoding="utf-8"))["projects"])


def projects_for_java(java_version: str, path: Path = PROJECTS_FILE) -> list[dict]:
    """Return projects supporting `java_version`."""
    return [p for p in load_projects(path) if java_version in p.get("java_versions", SUPPORTED_LTS)]


def parse_surefire_reports(repo_dir: Path) -> dict[str, int]:
    """Aggregate all `**/target/surefire-reports/TEST-*.xml` files."""
    totals = {"tests": 0, "failures": 0, "errors": 0, "skipped": 0, "suites": 0}
    for xml_path in repo_dir.rglob("TEST-*.xml"):
        if "surefire-reports" not in xml_path.parts:
            continue
        try:
            root = ET.parse(xml_path).getroot()
        except ET.ParseError:
            continue
        totals["suites"] += 1
        totals["tests"] += int(root.attrib.get("tests", "0"))
        totals["failures"] += int(root.attrib.get("failures", "0"))
        totals["errors"] += int(root.attrib.get("errors", "0"))
        totals["skipped"] += int(root.attrib.get("skipped", "0"))
    return totals


def build_maven_command(
    *,
    project: dict,
    ristretto_java: Path,
    ristretto_javac: Path | None,
    engine: str,
) -> list[str]:
    """Construct `mvn -B` command executing forked Surefire test JVMs on Ristretto."""
    cmd = [
        "mvn",
        "-B",
        *project["args"],
        f"-Djvm={ristretto_java}",
        "-DforkCount=1",
        "-DreuseForks=true",
        "-Dmaven.javadoc.skip=true",
        "-Dcheckstyle.skip=true",
        "-Dspotbugs.skip=true",
        "-Drat.skip=true",
        "-Denforcer.skip=true",
        "-Danimal.sniffer.skip=true",
    ]
    if engine == "int":
        cmd.append("-DargLine=-Xint")
    if ristretto_javac is not None:
        cmd.extend([
            "-Dmaven.compiler.fork=true",
            f"-Dmaven.compiler.executable={ristretto_javac}",
        ])
    return cmd


def main(argv: list[str] | None = None) -> int:
    catalog = {p["name"]: p for p in load_projects()}
    parser = argparse.ArgumentParser(description="Execute OSS Maven test suites on Ristretto JVM (Java 8-25)")
    parser.add_argument("--jdk", type=Path, required=True, help="Host JDK for Maven process & Ristretto runtime")
    parser.add_argument(
        "--java-version",
        choices=SUPPORTED_LTS,
        default=None,
        help="Target Java LTS version (auto-detected from --jdk/release if omitted)",
    )
    parser.add_argument("--ristretto-java", type=Path, required=True, help="Ristretto java executable")
    parser.add_argument("--ristretto-javac", type=Path, default=None, help="Optional Ristretto javac executable")
    parser.add_argument("--projects", nargs="+", choices=sorted(catalog.keys()), default=["slf4j-api", "commons-lang", "jackson-core"])
    parser.add_argument("--engine", choices=("jit", "int"), default="jit")
    parser.add_argument("--timeout", type=int, default=1800)
    parser.add_argument("--out-json", type=Path, required=True)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)

    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env["JAVA_HOME"] = str(jdk)
    env["JAVA_VERSION"] = java_version

    records = []
    failures = 0
    for name in args.projects:
        proj = catalog[name]
        if java_version not in proj.get("java_versions", SUPPORTED_LTS):
            print(f"[SKIP] oss-runtime/{name} not supported on Java {java_version}")
            records.append({
                "project": name,
                "category": proj["category"],
                "java_version": java_version,
                "engine": args.engine,
                "skipped": True,
                "ok": True,
            })
            continue
        work = CACHE_DIR / f"{name}-java{java_version}"
        if not work.exists():
            subprocess.run(
                ["git", "clone", "--depth", "1", "--branch", proj["ref"], proj["repo"], str(work)],
                check=True,
            )
        cmd = build_maven_command(
            project=proj,
            ristretto_java=args.ristretto_java.resolve(),
            ristretto_javac=args.ristretto_javac.resolve() if args.ristretto_javac else None,
            engine=args.engine,
        )
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, cwd=work, env=env, capture_output=True, text=True, timeout=args.timeout)
        wall_s = round(time.perf_counter() - t0, 3)
        surefire = parse_surefire_reports(work)
        ok = proc.returncode == 0 and surefire["failures"] == 0 and surefire["errors"] == 0
        if not ok:
            failures += 1
        records.append({
            "project": name,
            "category": proj["category"],
            "java_version": java_version,
            "engine": args.engine,
            "skipped": False,
            "ok": ok,
            "returncode": proc.returncode,
            "wall_seconds": wall_s,
            "surefire": surefire,
        })
        print(f"[{'OK' if ok else 'FAIL'}] oss-runtime/{name} (java{java_version}/{args.engine}) {surefire} ({wall_s}s)")

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "suite": "oss-runtime",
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
