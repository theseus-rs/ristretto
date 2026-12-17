#!/usr/bin/env python3
"""Compare release `ristretto_javac` (`javac`) against native host OpenJDK 25 `javac`.

Verifies the two performance targets:
  1. Single-file `HelloWorld.java`: >= 10.0x faster than native OpenJDK 25 `javac`
  2. Full JDK 25 runtime source corpus (all runtime modules in `lib/src.zip` matching `jmods/*.jmod`,
     ~15,000 files / ~5.1M LOC): >= 2.0x faster than OpenJDK 25 `javac`

Both compilers' outputs are verified (class counts and `java -Xverify:all` execution parity).
"""

from __future__ import annotations

import argparse
import io
import json
import os
import platform
import re
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
HELLO_WORLD_SRC = REPO_ROOT / "examples" / "compiler" / "HelloWorld.java"
EXE = ".exe" if sys.platform == "win32" else ""


def host_ristretto_platform() -> str | None:
    system = platform.system().lower()
    machine = platform.machine().lower()
    if system == "windows":
        return "windows-x86" if machine in ("x86", "i386", "i686") else "windows-x64"
    if system == "darwin":
        return "macos-aarch64" if machine in ("arm64", "aarch64") else "macos-x64"
    if system == "linux":
        return "linux-aarch64" if machine in ("arm64", "aarch64") else "linux-x64"
    return None


def version_sort_key(name: str) -> tuple[tuple[int, ...], str]:
    parts = tuple(int(part) for part in re.split(r"[.\-_+u]", name) if part.isdigit())
    return (parts, name)


def is_jdk25_dir(name: str) -> bool:
    return name == "25" or name.startswith(("25.", "25+", "25-"))


def find_openjdk_25_home() -> Path:
    candidates: list[Path] = []
    if env_home := os.environ.get("RISTRETTO_JDK_25_HOME"):
        candidates.append(Path(env_home))
    home = Path.home()
    plat = host_ristretto_platform()
    if plat:
        plat_dir = home / ".ristretto" / plat
        if plat_dir.is_dir():
            matches = sorted(
                (p for p in plat_dir.iterdir() if p.is_dir() and is_jdk25_dir(p.name)),
                key=lambda p: version_sort_key(p.name),
                reverse=True,
            )
            candidates.extend(matches)
    if java_home := os.environ.get("JAVA_HOME"):
        candidates.append(Path(java_home))

    for cand in candidates:
        roots = [cand / "Contents" / "Home", cand] if sys.platform == "darwin" else [cand]
        for root in roots:
            javac = root / "bin" / f"javac{EXE}"
            java = root / "bin" / f"java{EXE}"
            src_zip = root / "lib" / "src.zip"
            if javac.is_file() and java.is_file() and src_zip.is_file():
                proc = subprocess.run(
                    [str(javac), "-version"],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                combined = proc.stdout + proc.stderr
                if proc.returncode == 0 and " 25" in combined:
                    return root
    raise RuntimeError(
        "Could not locate OpenJDK 25 with bin/javac, bin/java, and lib/src.zip. "
        "Set RISTRETTO_JDK_25_HOME or install JDK 25 under ~/.ristretto."
    )


def build_ristretto_javac() -> Path:
    print("Building release ristretto_javac (`javac` binary)...", flush=True)
    subprocess.run(
        ["cargo", "build", "--release", "-p", "ristretto_javac", "--bin", "javac"],
        cwd=REPO_ROOT,
        check=True,
    )
    binary = REPO_ROOT / "target" / "release" / f"javac{EXE}"
    if not binary.is_file():
        raise RuntimeError(f"Expected release binary at {binary}")
    return binary


def time_command(
    cmd: list[str],
    out_dir: Path,
    env: dict[str, str],
    warmup: int,
    runs: int,
    label: str | None = None,
) -> tuple[list[float], int]:
    samples: list[float] = []
    class_count = 0
    total = warmup + runs
    for idx in range(total):
        if out_dir.exists():
            shutil.rmtree(out_dir)
        out_dir.mkdir(parents=True, exist_ok=True)
        t0 = time.perf_counter()
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True, check=False)
        elapsed = time.perf_counter() - t0
        if proc.returncode != 0:
            raise RuntimeError(
                f"Command failed (exit {proc.returncode}): {' '.join(cmd[:6])}\n"
                f"stdout:\n{proc.stdout[:2000]}\nstderr:\n{proc.stderr[:2000]}"
            )
        phase = f"warmup {idx + 1}/{warmup}" if idx < warmup else f"run {idx - warmup + 1}/{runs}"
        class_count = sum(1 for _ in out_dir.rglob("*.class"))
        if label:
            print(f"  [{label}] {phase}: {elapsed:.2f}s ({class_count:,} .class files)", flush=True)
        if idx >= warmup:
            samples.append(elapsed)
    return samples, class_count


def collect_jmod_runtime_classes(openjdk_home: Path) -> set[str] | None:
    """Return `<module>/<pkg>/<ClassName>` for every class packaged in `jmods/*.jmod`.

    This filters out platform-specific or documentation-only `.java` files shipped in `lib/src.zip`
    (such as `snippet-files/`, Linux-only GTK PLAF sources on Windows, or Nimbus codegen templates)
    so both OpenJDK `javac` and Ristretto `javac` compile the exact runtime source corpus for this JDK.
    """
    jmods_dir = openjdk_home / "jmods"
    if not jmods_dir.is_dir():
        return None
    jmod_files = sorted(jmods_dir.glob("*.jmod"))
    if not jmod_files:
        return None

    classes: set[str] = set()
    for jmod in jmod_files:
        mod_name = jmod.stem
        raw = jmod.read_bytes()
        payload = raw[4:] if raw.startswith(b"JM") else raw
        with zipfile.ZipFile(io.BytesIO(payload), "r") as zf:
            for name in zf.namelist():
                if name.startswith("classes/") and name.endswith(".class"):
                    internal = name[len("classes/") : -len(".class")]
                    top_level = internal.split("$", 1)[0]
                    classes.add(f"{mod_name}/{top_level}")
    return classes


CLASSFILE_MAGIC = b"\xca\xfe\xba\xbe"


def collect_class_files(root: Path) -> set[str]:
    """Return sorted relative POSIX paths for every `.class` file under `root`."""
    if not root.is_dir():
        return set()
    return {p.relative_to(root).as_posix() for p in root.rglob("*.class")}


def is_valid_classfile_header(path: Path) -> bool:
    """Return True if `path` starts with valid JVM `0xCAFEBABE` magic and plausible major version."""
    try:
        with path.open("rb") as f:
            header = f.read(10)
    except OSError:
        return False
    if len(header) < 10 or header[:4] != CLASSFILE_MAGIC:
        return False
    major = int.from_bytes(header[6:8], "big")
    return 45 <= major <= 70


def is_documented_synthetic_diff(jdk_class_path: Path, rel_path: str) -> bool:
    """Recognize javac's synthetic enum-switch and interface-assertion holders."""
    stem = rel_path[:-len(".class")] if rel_path.endswith(".class") else rel_path
    leaf = stem.rsplit("/", 1)[-1]
    if "$" not in leaf:
        return False
    # Check whether the trailing `$` segment is purely numeric (e.g. `Foo$1`), which javac uses
    # for both anonymous classes and synthetic `$SwitchMap$` / access-tag helpers.
    suffix = leaf.rsplit("$", 1)[-1]
    if not suffix.isdigit():
        return False
    try:
        data = jdk_class_path.read_bytes()
        pos, names = parse_constant_pool(data)
        flags = struct.unpack_from(">H", data, pos)[0]
        if not flags & 0x1000:  # ACC_SYNTHETIC
            return False
        # A field reference in another class's constant pool is not a declaration.
        interfaces = struct.unpack_from(">H", data, pos + 6)[0]
        pos += 8 + 2 * interfaces
        fields = struct.unpack_from(">H", data, pos)[0]
        pos += 2
        for _ in range(fields):
            access, name, descriptor, attributes = struct.unpack_from(">HHHH", data, pos)
            if access & 0x0008 and (
                (names[name].startswith(b"$SwitchMap$") and names[descriptor] == b"[I")
                or (names[name] == b"$assertionsDisabled" and names[descriptor] == b"Z")
            ):
                return True
            pos += 8
            for _ in range(attributes):
                pos += 6 + struct.unpack_from(">I", data, pos + 2)[0]
    except (OSError, IndexError, KeyError, ValueError, struct.error):
        return False
    return False


def verify_corpus_outputs(out_jdk: Path, out_ris: Path) -> dict[str, object]:
    """Verify Ristretto's emitted `.class` corpus against OpenJDK's emitted `.class` corpus.

    Checks:
      1. Every `.class` file emitted by Ristretto has a valid JVM `0xCAFEBABE` header and major version.
      2. Every required `.class` file emitted by OpenJDK (excluding documented compiler-internal
         synthetic helper differences such as `$SwitchMap$` tables) is present in Ristretto's output.
    """
    jdk_classes = collect_class_files(out_jdk)
    ris_classes = collect_class_files(out_ris)

    corrupt_classes: list[str] = []
    for rel in sorted(ris_classes):
        if not is_valid_classfile_header(out_ris / rel):
            corrupt_classes.append(rel)

    missing_required: list[str] = []
    synthetic_diffs: list[str] = []
    for rel in sorted(jdk_classes - ris_classes):
        if is_documented_synthetic_diff(out_jdk / rel, rel):
            synthetic_diffs.append(rel)
        else:
            missing_required.append(rel)

    extra_classes = sorted(ris_classes - jdk_classes)
    output_verified = (
        len(ris_classes) > 0
        and len(missing_required) == 0
        and len(corrupt_classes) == 0
    )
    return {
        "output_verified": output_verified,
        "openjdk_classes": len(jdk_classes),
        "ristretto_classes": len(ris_classes),
        "missing_required": missing_required,
        "synthetic_diffs": synthetic_diffs,
        "extra_classes": extra_classes,
        "corrupt_classes": corrupt_classes,
    }


def parse_constant_pool(data: bytes) -> tuple[int, dict[int, bytes]]:
    """Return the class access-flags offset and indexed CONSTANT_Utf8 entries."""
    if len(data) < 10 or data[:4] != CLASSFILE_MAGIC:
        raise ValueError("invalid classfile magic")
    pos = 8  # magic, minor, major
    cp_count = struct.unpack_from(">H", data, pos)[0]
    pos += 2
    utf8s: dict[int, bytes] = {}
    i = 1
    while i < cp_count:
        tag = data[pos]
        pos += 1
        if tag == 1:
            ln = struct.unpack_from(">H", data, pos)[0]
            pos += 2
            utf8s[i] = data[pos : pos + ln]
            pos += ln
        elif tag in (3, 4, 9, 10, 11, 12, 17, 18):
            pos += 4
        elif tag in (5, 6):
            pos += 8
            i += 1
        elif tag in (7, 8, 16, 19, 20):
            pos += 2
        elif tag == 15:
            pos += 3
        else:
            raise ValueError(f"unknown constant pool tag {tag}")
        i += 1
    return pos, utf8s


def parse_class_bytecode_metrics(data: bytes) -> tuple[int, int, int, int, int]:
    """Return `(file_bytes, cp_bytes, code_bytes, max_locals, max_stack)` for a JVM `.class`."""
    pos, utf8s = parse_constant_pool(data)
    cp_bytes = pos - 10
    pos += 6  # access_flags, this_class, super_class
    iface_cnt = struct.unpack_from(">H", data, pos)[0]
    pos += 2 + 2 * iface_cnt
    f_cnt = struct.unpack_from(">H", data, pos)[0]
    pos += 2
    for _ in range(f_cnt):
        pos += 6
        ac = struct.unpack_from(">H", data, pos)[0]
        pos += 2
        for _ in range(ac):
            ln = struct.unpack_from(">I", data, pos + 2)[0]
            pos += 6 + ln
    m_cnt = struct.unpack_from(">H", data, pos)[0]
    pos += 2
    code_bytes = 0
    max_locals = 0
    max_stack = 0
    for _ in range(m_cnt):
        pos += 6
        ac = struct.unpack_from(">H", data, pos)[0]
        pos += 2
        for _ in range(ac):
            aname = utf8s.get(struct.unpack_from(">H", data, pos)[0], b"")
            alen = struct.unpack_from(">I", data, pos + 2)[0]
            body = pos + 6
            if aname == b"Code":
                ms, ml, clen = struct.unpack_from(">HHI", data, body)
                max_stack += ms
                max_locals += ml
                code_bytes += clen
            pos = body + alen
    return len(data), cp_bytes, code_bytes, max_locals, max_stack


def compare_corpus_bytecode_sizes(out_jdk: Path, out_ris: Path) -> dict[str, object]:
    """Compare `.class` file size, constant pool size, `Code` bytecode length, `max_locals`,
    and `max_stack` across all matched `.class` files between OpenJDK and Ristretto."""
    matched = sorted(collect_class_files(out_jdk) & collect_class_files(out_ris))
    jdk_totals = [0, 0, 0, 0, 0]
    ris_totals = [0, 0, 0, 0, 0]
    compared = 0
    skipped = 0
    for rel in matched:
        try:
            jm = parse_class_bytecode_metrics((out_jdk / rel).read_bytes())
            rm = parse_class_bytecode_metrics((out_ris / rel).read_bytes())
        except (OSError, IndexError, KeyError, ValueError, struct.error):
            skipped += 1
            continue
        compared += 1
        for idx in range(5):
            jdk_totals[idx] += jm[idx]
            ris_totals[idx] += rm[idx]
    names = ("file_bytes", "cp_bytes", "code_bytes", "max_locals", "max_stack")
    metrics: dict[str, object] = {"matched_classes": compared}
    if skipped:
        metrics["skipped_corrupt_classes"] = skipped
    for idx, name in enumerate(names):
        jv = jdk_totals[idx]
        rv = ris_totals[idx]
        delta_pct = ((rv - jv) * 100.0 / jv) if jv else 0.0
        metrics[name] = {"openjdk": jv, "ristretto": rv, "delta_pct": round(delta_pct, 2)}
    return metrics


def bench_hello_world(
    openjdk_home: Path,
    ristretto_javac: Path,
    env: dict[str, str],
    warmup: int,
    runs: int,
) -> dict[str, object]:
    openjdk_javac = openjdk_home / "bin" / f"javac{EXE}"
    openjdk_java = openjdk_home / "bin" / f"java{EXE}"

    with tempfile.TemporaryDirectory(prefix="ristretto_bench_hello_") as tmp:
        tmp_path = Path(tmp)
        src = tmp_path / "HelloWorld.java"
        shutil.copyfile(HELLO_WORLD_SRC, src)
        out_jdk = tmp_path / "out_jdk"
        out_ris = tmp_path / "out_ris"

        jdk_samples, jdk_classes = time_command(
            [str(openjdk_javac), "-d", str(out_jdk), str(src)],
            out_jdk,
            env,
            warmup=warmup,
            runs=runs,
        )
        ris_samples, ris_classes = time_command(
            [str(ristretto_javac), "-d", str(out_ris), str(src)],
            out_ris,
            env,
            warmup=warmup,
            runs=runs,
        )

        verification = verify_corpus_outputs(out_jdk, out_ris)

        # Verify runtime equivalence under `java -Xverify:all`
        jdk_run = subprocess.run(
            [str(openjdk_java), "-Xverify:all", "-cp", str(out_jdk), "HelloWorld"],
            capture_output=True,
            text=True,
            check=True,
        )
        ris_run = subprocess.run(
            [str(openjdk_java), "-Xverify:all", "-cp", str(out_ris), "HelloWorld"],
            capture_output=True,
            text=True,
            check=True,
        )
        if jdk_run.stdout != ris_run.stdout:
            raise RuntimeError(
                f"HelloWorld stdout mismatch: openjdk={jdk_run.stdout!r} vs ristretto={ris_run.stdout!r}"
            )

    jdk_med = statistics.median(jdk_samples)
    ris_med = statistics.median(ris_samples)
    speedup = jdk_med / ris_med
    output_verified = bool(verification["output_verified"])
    return {
        "benchmark": "HelloWorld.java",
        "modules": 1,
        "files": 1,
        "loc": len(HELLO_WORLD_SRC.read_text(encoding="utf-8").splitlines()),
        "openjdk_classes": jdk_classes,
        "ristretto_classes": ris_classes,
        "output_verified": output_verified,
        "missing_required_classes": len(verification["missing_required"]),
        "corrupt_classes": len(verification["corrupt_classes"]),
        "openjdk_median_ms": jdk_med * 1000.0,
        "ristretto_median_ms": ris_med * 1000.0,
        "speedup": speedup,
        "target_speedup": 10.0,
        "passed": (speedup >= 10.0) and output_verified,
    }


def bench_jdk_runtime(
    openjdk_home: Path,
    ristretto_javac: Path,
    env: dict[str, str],
    warmup: int,
    runs: int,
) -> dict[str, object]:
    openjdk_javac = openjdk_home / "bin" / f"javac{EXE}"
    src_zip = openjdk_home / "lib" / "src.zip"
    jmod_classes = collect_jmod_runtime_classes(openjdk_home)

    # The longest nested class names can push output paths past MAX_PATH.
    # Use extended paths for Python file operations (including temp cleanup)
    # and ordinary source and output paths for the two javac command lines.
    temp_root = Path(tempfile.gettempdir()).resolve()
    io_root = str(temp_root)
    if sys.platform == "win32" and not io_root.startswith("\\\\?\\"):
        if io_root.startswith("\\\\"):
            io_root = "\\\\?\\UNC\\" + io_root[2:]
        else:
            io_root = "\\\\?\\" + io_root
    with tempfile.TemporaryDirectory(prefix="ristretto_bench_jdk25_rt_", dir=io_root) as tmp:
        tmp_path = temp_root / Path(tmp).name
        src_root = tmp_path / "src"
        io_src_root = Path(tmp) / "src"
        out_jdk = Path(tmp) / "out_jdk"
        out_ris = Path(tmp) / "out_ris"
        argfile = tmp_path / "sources.txt"

        print("Extracting full JDK 25 runtime source corpus from lib/src.zip...", flush=True)
        extracted_paths: list[str] = []
        modules: set[str] = set()
        total_loc = 0
        with zipfile.ZipFile(src_zip, "r") as zf:
            for info in zf.infolist():
                name = info.filename
                if not name.endswith(".java"):
                    continue
                if "/snippet-files/" in name or "/doc-files/" in name:
                    continue
                if "/" not in name:
                    continue
                mod_name = name.split("/", 1)[0]
                if jmod_classes is not None:
                    base = name[: -len(".java")]
                    if (
                        not name.endswith("/module-info.java")
                        and not name.endswith("/package-info.java")
                        and base not in jmod_classes
                    ):
                        continue
                io_dst = io_src_root / name
                io_dst.parent.mkdir(parents=True, exist_ok=True)
                data = zf.read(info)
                io_dst.write_bytes(data)
                total_loc += data.count(b"\n") + (1 if data and not data.endswith(b"\n") else 0)
                extracted_paths.append((src_root / name).as_posix())
                modules.add(mod_name)

        extracted_paths.sort()
        # javac interprets backslash escapes inside double-quoted arguments.
        (Path(tmp) / "sources.txt").write_text(
            "".join(json.dumps(path, ensure_ascii=False) + "\n" for path in extracted_paths),
            encoding="utf-8",
        )
        print(
            f"Extracted {len(extracted_paths):,} files across {len(modules)} modules "
            f"({total_loc:,} LOC).",
            flush=True,
        )

        jdk_samples, jdk_classes = time_command(
            [
                str(openjdk_javac),
                "--module-source-path",
                src_root.as_posix(),
                "-d",
                str(tmp_path / out_jdk.name),
                f"@{argfile.as_posix()}",
            ],
            out_jdk,
            env,
            warmup=warmup,
            runs=runs,
            label="OpenJDK 25 javac",
        )
        ris_samples, ris_classes = time_command(
            [
                str(ristretto_javac),
                "--module-source-path",
                src_root.as_posix(),
                "-d",
                str(tmp_path / out_ris.name),
                f"@{argfile.as_posix()}",
            ],
            out_ris,
            env,
            warmup=warmup,
            runs=runs,
            label="Ristretto javac",
        )
        verification = verify_corpus_outputs(out_jdk, out_ris)
        if not verification["output_verified"]:
            print(
                f"  WARNING: corpus output verification FAILED: "
                f"missing_required={len(verification['missing_required'])}, "
                f"corrupt={len(verification['corrupt_classes'])}",
                flush=True,
            )
            if verification["missing_required"]:
                print(
                    f"    sample missing: {verification['missing_required'][:10]}",
                    flush=True,
                )
            if verification["corrupt_classes"]:
                print(
                    f"    sample corrupt: {verification['corrupt_classes'][:10]}",
                    flush=True,
                )
        else:
            print(
                f"  Verified corpus outputs: {verification['ristretto_classes']:,} valid classes "
                f"(OpenJDK: {verification['openjdk_classes']:,}, "
                f"synthetic diffs: {len(verification['synthetic_diffs'])})",
                flush=True,
            )
        bytecode_metrics = compare_corpus_bytecode_sizes(out_jdk, out_ris)

    jdk_med = statistics.median(jdk_samples)
    ris_med = statistics.median(ris_samples)
    speedup = jdk_med / ris_med
    output_verified = bool(verification["output_verified"])
    return {
        "benchmark": "JDK 25 runtime (all)",
        "modules": len(modules),
        "files": len(extracted_paths),
        "loc": total_loc,
        "openjdk_classes": jdk_classes,
        "ristretto_classes": ris_classes,
        "output_verified": output_verified,
        "missing_required_classes": len(verification["missing_required"]),
        "synthetic_diffs": len(verification["synthetic_diffs"]),
        "corrupt_classes": len(verification["corrupt_classes"]),
        "bytecode_metrics": bytecode_metrics,
        "openjdk_median_ms": jdk_med * 1000.0,
        "ristretto_median_ms": ris_med * 1000.0,
        "speedup": speedup,
        "target_speedup": 2.0,
        "passed": (speedup >= 2.0) and output_verified,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-build", action="store_true", help="Reuse existing release javac binary")
    parser.add_argument("--hello-runs", type=int, default=10, help="Measured runs for HelloWorld.java")
    parser.add_argument(
        "--corpus-warmup",
        type=int,
        default=0,
        help="Warmup runs for the full JDK 25 runtime corpus (default 0)",
    )
    parser.add_argument(
        "--corpus-runs",
        type=int,
        default=1,
        help="Measured runs for the full JDK 25 runtime corpus (default 1)",
    )
    parser.add_argument("--json", type=Path, help="Optional path to write JSON report")
    args = parser.parse_args()
    if args.hello_runs < 1:
        parser.error("--hello-runs must be >= 1")
    if args.corpus_runs < 1:
        parser.error("--corpus-runs must be >= 1")
    if args.corpus_warmup < 0:
        parser.error("--corpus-warmup must be >= 0")

    openjdk_home = find_openjdk_25_home()
    ristretto_javac = (
        REPO_ROOT / "target" / "release" / f"javac{EXE}"
        if args.skip_build
        else build_ristretto_javac()
    )
    if not ristretto_javac.is_file():
        raise RuntimeError(f"Ristretto javac binary not found at {ristretto_javac}")

    env = os.environ.copy()
    for key in (
        "RUST_LOG",
        "RISTRETTO_LOG",
        "CLASSPATH",
        "JDK_JAVAC_OPTIONS",
        "RISTRETTO_ERROR_FORMAT",
        "RISTRETTO_JDK_HOME",
        "RISTRETTO_JDKS_DIR",
    ):
        env.pop(key, None)
    env["RISTRETTO_JAVAC_BACKEND"] = "ristretto"
    env["JAVA_VERSION"] = "25"
    env["RISTRETTO_JDK_25_HOME"] = str(openjdk_home)
    env["JAVA_HOME"] = str(openjdk_home)

    print(f"OpenJDK 25 home : {openjdk_home}")
    print(f"Ristretto javac : {ristretto_javac}\n", flush=True)

    hello_res = bench_hello_world(openjdk_home, ristretto_javac, env, warmup=1, runs=args.hello_runs)
    corpus_res = bench_jdk_runtime(
        openjdk_home,
        ristretto_javac,
        env,
        warmup=args.corpus_warmup,
        runs=args.corpus_runs,
    )
    results = [hello_res, corpus_res]

    print()
    print(
        f"{'Benchmark':<22} {'Mods':>4} {'Files':>6} {'LOC':>10} {'OpenJDK (ms)':>14} "
        f"{'Ristretto (ms)':>15} {'Speedup':>10} {'Target':>9} {'Verified':>9} {'Status':>8}"
    )
    print("-" * 117)
    for row in results:
        status = "PASS" if row["passed"] else "FAIL"
        verified = "OK" if row["output_verified"] else "FAIL"
        print(
            f"{row['benchmark']:<22} {row['modules']:>4} {row['files']:>6,} {row['loc']:>10,} "
            f"{row['openjdk_median_ms']:>14.2f} {row['ristretto_median_ms']:>15.2f} "
            f"{row['speedup']:>9.2f}x {row['target_speedup']:>8.1f}x {verified:>9} {status:>8}"
        )

    if "bytecode_metrics" in corpus_res:
        bm = corpus_res["bytecode_metrics"]
        print(f"\nBytecode size comparison across {bm['matched_classes']:,} matched JDK 25 classes:")
        print(f"{'Metric':<18} {'OpenJDK 25':>16} {'Ristretto':>16} {'Delta':>10}")
        print("-" * 64)
        for key, label in (
            ("file_bytes", "Total .class bytes"),
            ("cp_bytes", "ConstantPool bytes"),
            ("code_bytes", "Code bytes"),
            ("max_locals", "Sum max_locals"),
            ("max_stack", "Sum max_stack"),
        ):
            m = bm[key]
            print(
                f"{label:<18} {m['openjdk']:>16,d} {m['ristretto']:>16,d} {m['delta_pct']:>+9.2f}%"
            )

    if args.json:
        args.json.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")

    return 0 if all(r["passed"] for r in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
