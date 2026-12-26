#!/usr/bin/env python3
"""Download, SHA-256 verify, and compile unmodified AWFY + SciMark2 sources.

Pure Python 3.11+ standard library only (cross-platform: Windows, Linux, macOS).
Downloads upstream archives into a gitignored `.cache/` directory, verifies exact
pinned SHA-256 digests, and compiles all Java sources with `javac --release 8`
into `build/classes/` alongside `StandardBenchDriver.java`.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
DEFAULT_CACHE_DIR = HERE / ".cache"
DEFAULT_BUILD_DIR = HERE / "build"

# Pinned upstream benchmark distributions (MIT & NIST Public Domain).
AWFY_COMMIT = "d3faaf2f9a003c522d900f14acde245afc99c4f7"
AWFY_URL = f"https://github.com/smarr/are-we-fast-yet/archive/{AWFY_COMMIT}.zip"
AWFY_SHA256 = "4f394e9d027735d0439b9f26a85f7dad2a22dc8b55a93b5a70162a6f30323add"

SCIMARK2_URL = "https://math.nist.gov/scimark2/scimark2src.zip"
SCIMARK2_SHA256 = "16481e1aa1fc9666ea1a566ada7a5d8f4a51e7939ed1b208b96bd96c1c13fca3"

# Pure-Java headless SciMark 2.0 kernel sources (excludes legacy java.applet UI).
SCIMARK2_KERNEL_FILES = (
    "jnt/scimark2/Constants.java",
    "jnt/scimark2/FFT.java",
    "jnt/scimark2/Jacobi.java",
    "jnt/scimark2/LU.java",
    "jnt/scimark2/MonteCarlo.java",
    "jnt/scimark2/Random.java",
    "jnt/scimark2/SOR.java",
    "jnt/scimark2/SparseCompRow.java",
    "jnt/scimark2/Stopwatch.java",
    "jnt/scimark2/kernel.java",
)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest().lower()


def sha256_tree(root: Path, suffix: str = ".class") -> str:
    """Deterministic SHA-256 over all files matching `suffix` under `root`."""
    h = hashlib.sha256()
    files = sorted(
        (p.relative_to(root).as_posix(), p)
        for p in root.rglob(f"*{suffix}")
        if p.is_file()
    )
    for rel, path in files:
        h.update(rel.encode("utf-8"))
        h.update(b"\0")
        h.update(sha256_file(path).encode("ascii"))
        h.update(b"\n")
    return h.hexdigest().lower()


def download_verified(url: str, dest: Path, expected_sha256: str) -> Path:
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists():
        actual = sha256_file(dest)
        if actual == expected_sha256.lower():
            return dest
        dest.unlink()

    tmp = dest.with_suffix(dest.suffix + ".tmp")
    req = urllib.request.Request(url, headers={"User-Agent": "ristretto-benchmark-harness/1.0"})
    with urllib.request.urlopen(req, timeout=120) as resp, tmp.open("wb") as out:
        shutil.copyfileobj(resp, out)
    actual = sha256_file(tmp)
    if actual != expected_sha256.lower():
        tmp.unlink(missing_ok=True)
        raise RuntimeError(
            f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {actual}"
        )
    tmp.replace(dest)
    return dest


def extract_zip(archive: Path, dest_dir: Path) -> None:
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive, "r") as zf:
        zf.extractall(dest_dir)


def find_javac(jdk_home: Path) -> Path:
    exe = "javac.exe" if os.name == "nt" else "javac"
    javac = jdk_home / "bin" / exe
    if not javac.is_file():
        raise FileNotFoundError(f"javac not found at {javac}")
    return javac


def ensure_sources(cache_dir: Path) -> tuple[Path, Path]:
    awfy_zip = download_verified(AWFY_URL, cache_dir / "awfy.zip", AWFY_SHA256)
    scimark_zip = download_verified(SCIMARK2_URL, cache_dir / "scimark2src.zip", SCIMARK2_SHA256)

    awfy_root = cache_dir / "awfy_src" / f"are-we-fast-yet-{AWFY_COMMIT}" / "benchmarks" / "Java" / "src"
    if not (awfy_root / "Benchmark.java").is_file():
        extract_zip(awfy_zip, cache_dir / "awfy_src")
    if not (awfy_root / "Benchmark.java").is_file():
        raise RuntimeError(f"Expected AWFY sources at {awfy_root}")

    scimark_root = cache_dir / "scimark_src"
    if not (scimark_root / "jnt" / "scimark2" / "FFT.java").is_file():
        extract_zip(scimark_zip, scimark_root)
    for rel in SCIMARK2_KERNEL_FILES:
        if not (scimark_root / rel).is_file():
            raise RuntimeError(f"Missing expected SciMark2 source: {rel}")

    return awfy_root, scimark_root


def build_classes(
    jdk_home: Path,
    cache_dir: Path = DEFAULT_CACHE_DIR,
    build_dir: Path = DEFAULT_BUILD_DIR,
    force: bool = False,
) -> dict[str, object]:
    awfy_src, scimark_src = ensure_sources(cache_dir)
    driver_src = HERE / "StandardBenchDriver.java"
    if not driver_src.is_file():
        raise FileNotFoundError(f"Driver source missing: {driver_src}")

    driver_sha = sha256_file(driver_src)
    classes_dir = build_dir / "classes"
    manifest_path = build_dir / "build-manifest.json"

    if not force and manifest_path.is_file() and classes_dir.is_dir():
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
            if (
                manifest.get("awfy_sha256") == AWFY_SHA256
                and manifest.get("scimark2_sha256") == SCIMARK2_SHA256
                and manifest.get("driver_sha256") == driver_sha
                and manifest.get("classes_sha256") == sha256_tree(classes_dir, ".class")
            ):
                manifest["classes_dir"] = str(classes_dir)
                return manifest
        except (OSError, json.JSONDecodeError):
            pass

    if classes_dir.exists():
        shutil.rmtree(classes_dir)
    classes_dir.mkdir(parents=True, exist_ok=True)

    java_files: list[Path] = []
    java_files.extend(sorted(awfy_src.rglob("*.java")))
    java_files.extend(scimark_src / rel for rel in SCIMARK2_KERNEL_FILES)
    java_files.append(driver_src)

    argfile = build_dir / "sources.txt"
    # Quote paths for javac @argfile compatibility on Windows paths with spaces.
    argfile.write_text(
        "\n".join(f'"{p.as_posix()}"' for p in java_files) + "\n",
        encoding="utf-8",
    )

    javac = find_javac(jdk_home)
    is_jdk8 = not (jdk_home / "lib" / "modules").is_file()
    release_flags = ["-source", "8", "-target", "8"] if is_jdk8 else ["--release", "8"]
    cmd = [
        str(javac),
        *release_flags,
        "-Xlint:none",
        "-d",
        str(classes_dir),
        f"@{argfile}",
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"javac compilation failed (exit {proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
        )

    classes_sha = sha256_tree(classes_dir, ".class")
    manifest = {
        "awfy_commit": AWFY_COMMIT,
        "awfy_url": AWFY_URL,
        "awfy_sha256": AWFY_SHA256,
        "scimark2_url": SCIMARK2_URL,
        "scimark2_sha256": SCIMARK2_SHA256,
        "driver_sha256": driver_sha,
        "classes_sha256": classes_sha,
        "source_count": len(java_files),
        "class_count": sum(1 for _ in classes_dir.rglob("*.class")),
        "classes_dir": str(classes_dir),
    }
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser(description="Fetch, verify, and compile AWFY + SciMark2")
    parser.add_argument("--jdk", type=Path, required=True, help="Path to JDK 25 home directory")
    parser.add_argument("--cache-dir", type=Path, default=DEFAULT_CACHE_DIR)
    parser.add_argument("--build-dir", type=Path, default=DEFAULT_BUILD_DIR)
    parser.add_argument("--force", action="store_true", help="Force clean recompilation")
    args = parser.parse_args()

    manifest = build_classes(args.jdk, args.cache_dir, args.build_dir, force=args.force)
    print(json.dumps(manifest, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
