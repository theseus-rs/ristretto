#!/usr/bin/env python3
"""Curated OpenJDK `jtreg` subset runner targeting Ristretto's `java` and `javac` binaries across
all supported Java LTS releases (8, 11, 17, 21, 25).

Never vendors GPL OpenJDK tests: sparse-checkouts only the selected test subdirectories from the
matching OpenJDK LTS repo into a gitignored `.cache/` folder and drives an external `jtreg` binary.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import time

HERE = Path(__file__).resolve().parent
SUBSETS_MANIFEST = HERE / "subsets.json"
CACHE_DIR = HERE / ".cache"

SUPPORTED_LTS = ("8", "11", "17", "21", "25")

STATS_RE = re.compile(
    r"Test results:\s*(?:passed:\s*(?P<passed>\d+))?"
    r"(?:;\s*failed:\s*(?P<failed>\d+))?"
    r"(?:;\s*error:\s*(?P<error>\d+))?"
)


def detect_java_version(jdk_home: Path) -> str:
    release_file = jdk_home / "release"
    if release_file.is_file():
        text = release_file.read_text(encoding="utf-8", errors="ignore")
        m = re.search(r'^JAVA_VERSION="(?:1\.)?(\d+)', text, re.MULTILINE)
        if m and m.group(1) in SUPPORTED_LTS:
            return m.group(1)
    return "25"


def load_manifest(manifest_path: Path = SUBSETS_MANIFEST) -> dict:
    return json.loads(manifest_path.read_text(encoding="utf-8"))


def load_subsets(manifest_path: Path = SUBSETS_MANIFEST) -> dict[str, dict]:
    return dict(load_manifest(manifest_path)["subsets"])


def resolve_subset_paths(spec: dict, java_version: str) -> list[str]:
    """Resolve the test paths for `spec` at `java_version` (using the highest threshold <= version)."""
    if java_version not in spec["java_versions"]:
        raise ValueError(
            f"Subset is not supported on Java {java_version} (supported: {spec['java_versions']})"
        )
    paths_by_java: dict[str, list[str]] = spec["paths_by_java"]
    target = int(java_version)
    eligible = sorted((int(k), v) for k, v in paths_by_java.items() if int(k) <= target)
    if not eligible:
        raise ValueError(f"No path mapping found for Java {java_version}")
    return list(eligible[-1][1])


def parse_jtreg_stats(text: str) -> dict[str, int]:
    """Parse `jtreg` summary line (`Test results: passed: N; failed: M; error: K`)."""
    m = STATS_RE.search(text)
    if not m:
        return {"passed": 0, "failed": 0, "error": 0}
    return {
        "passed": int(m.group("passed") or 0),
        "failed": int(m.group("failed") or 0),
        "error": int(m.group("error") or 0),
    }


def create_ristretto_jdk_overlay(
    *,
    base_jdk: Path,
    overlay_dir: Path,
    ristretto_java: Path | None,
    ristretto_javac: Path | None,
) -> Path:
    """Create a lightweight JDK overlay directory replacing `bin/java` and/or `bin/javac`."""
    if overlay_dir.exists():
        shutil.rmtree(overlay_dir)
    bin_dir = overlay_dir / "bin"
    bin_dir.mkdir(parents=True, exist_ok=True)
    for entry in base_jdk.iterdir():
        if entry.name == "bin":
            continue
        target = overlay_dir / entry.name
        try:
            target.symlink_to(entry, target_is_directory=entry.is_dir())
        except OSError:
            if entry.is_dir():
                shutil.copytree(entry, target)
            else:
                shutil.copy2(entry, target)

    exe = ".exe" if os.name == "nt" else ""
    for tool in (base_jdk / "bin").iterdir():
        dst = bin_dir / tool.name
        if ristretto_java and tool.name == f"java{exe}":
            shutil.copy2(ristretto_java, dst)
        elif ristretto_javac and tool.name == f"javac{exe}":
            shutil.copy2(ristretto_javac, dst)
        else:
            try:
                dst.symlink_to(tool)
            except OSError:
                shutil.copy2(tool, dst)
    if os.name != "nt":
        for name in ("java", "javac"):
            p = bin_dir / name
            if p.is_file():
                p.chmod(p.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return overlay_dir


def build_jtreg_command(
    *,
    jtreg_bin: Path,
    test_jdk: Path,
    compile_jdk: Path,
    work_dir: Path,
    report_dir: Path,
    test_paths: list[Path],
    concurrency: int,
    timeout_factor: float,
    extra_vm_opts: list[str],
) -> list[str]:
    cmd = [
        str(jtreg_bin),
        "-othervm",
        f"-concurrency:{concurrency}",
        f"-timeoutFactor:{timeout_factor}",
        f"-testjdk:{test_jdk}",
        f"-compilejdk:{compile_jdk}",
        f"-w:{work_dir}",
        f"-r:{report_dir}",
        "-va",
    ]
    for opt in extra_vm_opts:
        cmd.append(f"-vmoption:{opt}")
    cmd.extend(str(p) for p in test_paths)
    return cmd


def ensure_openjdk_subset(
    cache_dir: Path,
    java_version: str,
    repo_url: str,
    rel_paths: list[str],
) -> Path:
    repo_dir = cache_dir / f"jdk{java_version}u"
    cache_dir.mkdir(parents=True, exist_ok=True)
    if not repo_dir.exists():
        subprocess.run(
            ["git", "clone", "--depth", "1", "--filter=blob:none", "--sparse", repo_url, str(repo_dir)],
            check=True,
        )
    if java_version == "8":
        roots = ["hotspot/test/TEST.ROOT", "hotspot/test/testlibrary", "jdk/test/TEST.ROOT", "langtools/test/TEST.ROOT"]
    else:
        roots = ["test/lib", "test/hotspot/jtreg/TEST.ROOT", "test/jdk/TEST.ROOT", "test/langtools/TEST.ROOT"]
    subprocess.run(["git", "sparse-checkout", "add", *roots, *rel_paths], cwd=repo_dir, check=True)
    return repo_dir


def main(argv: list[str] | None = None) -> int:
    manifest = load_manifest()
    subsets = manifest["subsets"]
    parser = argparse.ArgumentParser(description="Run curated OpenJDK jtreg subsets on Ristretto (Java 8-25)")
    parser.add_argument("--jdk", type=Path, required=True, help="Host OpenJDK home")
    parser.add_argument(
        "--java-version",
        choices=SUPPORTED_LTS,
        default=None,
        help="Target Java LTS version (auto-detected from --jdk/release if omitted)",
    )
    parser.add_argument("--jtreg", type=Path, required=True, help="Path to jtreg executable")
    parser.add_argument("--ristretto-java", type=Path, default=None)
    parser.add_argument("--ristretto-javac", type=Path, default=None)
    parser.add_argument("--subsets", nargs="+", choices=sorted(subsets.keys()), default=["hotspot-runtime"])
    parser.add_argument("--concurrency", type=int, default=4)
    parser.add_argument("--timeout-factor", type=float, default=4.0)
    parser.add_argument("--vmoption", action="append", default=[])
    parser.add_argument("--timeout", type=int, default=3600)
    parser.add_argument("--out-json", type=Path, required=True)
    args = parser.parse_args(argv)

    jdk = args.jdk.resolve()
    java_version = args.java_version or detect_java_version(jdk)
    repo_url = manifest["openjdk_repos"][java_version]

    overlay = create_ristretto_jdk_overlay(
        base_jdk=jdk,
        overlay_dir=CACHE_DIR / f"ristretto-jdk{java_version}-overlay",
        ristretto_java=args.ristretto_java.resolve() if args.ristretto_java else None,
        ristretto_javac=args.ristretto_javac.resolve() if args.ristretto_javac else None,
    )

    env = dict(os.environ)
    env["JAVA_VERSION"] = java_version
    env["JAVA_HOME"] = str(jdk)

    records = []
    total_failures = 0
    for name in args.subsets:
        spec = subsets[name]
        if java_version not in spec["java_versions"]:
            print(f"[SKIP] jtreg/{name} not applicable to Java {java_version}")
            records.append({
                "subset": name,
                "java_version": java_version,
                "mode": spec["mode"],
                "skipped": True,
                "ok": True,
            })
            continue
        rel_paths = resolve_subset_paths(spec, java_version)
        repo_dir = ensure_openjdk_subset(CACHE_DIR, java_version, repo_url, rel_paths)
        work_dir = args.out_json.resolve().parent / f"jtwork-java{java_version}-{name}"
        report_dir = args.out_json.resolve().parent / f"jtreport-java{java_version}-{name}"
        cmd = build_jtreg_command(
            jtreg_bin=args.jtreg.resolve(),
            test_jdk=overlay,
            compile_jdk=overlay if spec["mode"] == "javac" else jdk,
            work_dir=work_dir,
            report_dir=report_dir,
            test_paths=[repo_dir / p for p in rel_paths],
            concurrency=args.concurrency,
            timeout_factor=args.timeout_factor,
            extra_vm_opts=args.vmoption,
        )
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=args.timeout)
        wall_s = round(time.perf_counter() - t0, 3)
        stats = parse_jtreg_stats(proc.stdout + "\n" + proc.stderr)
        ok = proc.returncode == 0 and stats["failed"] == 0 and stats["error"] == 0
        if not ok:
            total_failures += 1
        records.append({
            "subset": name,
            "java_version": java_version,
            "mode": spec["mode"],
            "skipped": False,
            "ok": ok,
            "returncode": proc.returncode,
            "wall_seconds": wall_s,
            "stats": stats,
        })
        print(f"[{'OK' if ok else 'FAIL'}] jtreg/{name} (java{java_version}) {stats} ({wall_s}s)")

    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    args.out_json.write_text(
        json.dumps(
            {
                "schema_version": 1,
                "suite": "jtreg",
                "java_version": java_version,
                "failures": total_failures,
                "records": records,
            },
            indent=2,
        )
        + "\n",
        encoding="utf-8",
    )
    return 1 if total_failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
