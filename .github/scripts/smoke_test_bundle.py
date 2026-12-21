#!/usr/bin/env python3
"""Run the offline Homebrew-equivalent smoke test against a directory of built Ristretto binaries."""

from __future__ import annotations

import argparse
from pathlib import Path
import subprocess
import tempfile

from package_ristretto_bundle import TOOLS, binary_extension, tools_for_target


def run_checked(cmd: list[str], *, cwd: Path) -> str:
    result = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(cmd)}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result.stdout + result.stderr


def smoke_test_bin_dir(bin_dir: Path, *, expected_version: str | None = None, target: str = "") -> None:
    bin_dir = bin_dir.resolve()
    ext = binary_extension(target) if target else ""
    expected_tools = tools_for_target(target) if target else list(TOOLS)

    missing = [
        bin_dir / f"{tool.binary}{ext}"
        for tool in expected_tools
        if not (bin_dir / f"{tool.binary}{ext}").is_file()
    ]
    if missing:
        raise FileNotFoundError(
            "missing expected Ristretto binaries:\n" + "\n".join(f"  - {p}" for p in missing)
        )

    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        java_bin = str(bin_dir / f"java{ext}")
        javac_bin = str(bin_dir / f"javac{ext}")
        javap_bin = str(bin_dir / f"javap{ext}")
        jar_bin = str(bin_dir / f"jar{ext}")

        version_out = run_checked([java_bin, "--version"], cwd=work)
        if expected_version and expected_version not in version_out:
            raise AssertionError(
                f"expected version {expected_version!r} in `java --version` output, got: {version_out!r}"
            )

        src_dir = work / "src"
        (src_dir / "java" / "lang").mkdir(parents=True)
        (src_dir / "java" / "lang" / "Object.java").write_text(
            "package java.lang;\npublic class Object {}\n",
            encoding="utf-8",
        )
        (src_dir / "Hello.java").write_text(
            "public class Hello {\n  public static int answer() {\n    return 42;\n  }\n}\n",
            encoding="utf-8",
        )

        out_dir = work / "classes"
        out_dir.mkdir()
        run_checked(
            [
                javac_bin,
                "--system",
                "none",
                "-d",
                str(out_dir),
                str(src_dir / "java" / "lang" / "Object.java"),
                str(src_dir / "Hello.java"),
            ],
            cwd=work,
        )
        hello_class = out_dir / "Hello.class"
        if not hello_class.is_file():
            raise AssertionError(f"javac did not produce {hello_class}")

        javap_out = run_checked([javap_bin, "-c", str(hello_class)], cwd=work)
        if "public static int answer();" not in javap_out:
            raise AssertionError(f"unexpected javap output:\n{javap_out}")

        jar_path = work / "hello.jar"
        run_checked(
            [jar_bin, "--create", "--file", str(jar_path), "-C", str(out_dir), "Hello.class"],
            cwd=work,
        )
        jar_list = run_checked([jar_bin, "--list", "--file", str(jar_path)], cwd=work)
        if "Hello.class" not in jar_list:
            raise AssertionError(f"Hello.class missing from jar listing:\n{jar_list}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True, help="Directory containing built CLI binaries")
    parser.add_argument("--expected-version", help="Expected version string in `java --version`")
    parser.add_argument("--target", default="", help="Optional Rust target triple for binary extension/tool set")
    args = parser.parse_args(argv)
    smoke_test_bin_dir(args.bin_dir, expected_version=args.expected_version, target=args.target)
    print(f"Offline Ristretto bundle smoke test passed for {args.bin_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
