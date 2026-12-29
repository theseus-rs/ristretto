#!/usr/bin/env python3
"""Build and package the unified Ristretto CLI toolchain bundle for a target triple."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import zipfile


@dataclass(frozen=True)
class ToolSpec:
    package: str
    binary: str
    has_cli: bool = False
    has_audio_gui: bool = False
    has_tls: bool = False
    extra_features: tuple[str, ...] = ()
    supports_wasm: bool = True


TOOLS: tuple[ToolSpec, ...] = (
    ToolSpec("ristretto_appletviewer", "appletviewer", has_cli=True, has_audio_gui=True, has_tls=True),
    ToolSpec("ristretto_jar", "jar", has_cli=True),
    ToolSpec("ristretto_jarsigner", "jarsigner", has_cli=True, has_tls=True),
    ToolSpec("ristretto_java", "java", has_audio_gui=True, has_tls=True, extra_features=("mimalloc",)),
    ToolSpec(
        "ristretto_javac",
        "javac",
        has_tls=True,
        extra_features=("mimalloc", "openjdk", "ristretto"),
    ),
    ToolSpec("ristretto_javadoc", "javadoc", has_cli=True, has_tls=True),
    ToolSpec("ristretto_javap", "javap"),
    ToolSpec("ristretto_javaws", "javaws", has_cli=True, has_audio_gui=True, has_tls=True),
    ToolSpec("ristretto_jdb", "jdb", has_cli=True),
    ToolSpec("ristretto_jdeprscan", "jdeprscan", has_cli=True),
    ToolSpec("ristretto_jdeps", "jdeps", has_cli=True),
    ToolSpec("ristretto_jfr", "jfr", has_cli=True),
    ToolSpec("ristretto_jimage", "jimage", has_cli=True),
    ToolSpec("ristretto_jlink", "jlink", has_cli=True),
    ToolSpec("ristretto_jmod", "jmod", has_cli=True),
    ToolSpec("ristretto_jnativescan", "jnativescan", has_cli=True),
    ToolSpec("ristretto_jshell", "jshell", has_cli=True, has_tls=True),
    ToolSpec("ristretto_keytool", "keytool", has_cli=True, has_tls=True),
    ToolSpec("ristretto_lsp", "ristretto-lsp", has_cli=True, has_tls=True, supports_wasm=False),
    ToolSpec("ristretto_serialver", "serialver", has_cli=True),
)

ARCHIVE_DOCS: tuple[str, ...] = ("LICENSE-APACHE", "LICENSE-MIT", "README.md")
DETERMINISTIC_MTIME = 1704067200  # 2024-01-01T00:00:00Z
DETERMINISTIC_ZIP_TIME = (2024, 1, 1, 0, 0, 0)


def is_wasm_target(target: str) -> bool:
    return target.startswith("wasm")


def is_windows_target(target: str) -> bool:
    return "-windows-" in target


def binary_extension(target: str) -> str:
    if is_windows_target(target):
        return ".exe"
    if is_wasm_target(target):
        return ".wasm"
    return ""


def archive_filename(target: str) -> str:
    ext = ".zip" if is_windows_target(target) else ".tar.xz"
    return f"ristretto-{target}{ext}"


def tools_for_target(target: str) -> list[ToolSpec]:
    if is_wasm_target(target):
        return [tool for tool in TOOLS if tool.supports_wasm]
    return list(TOOLS)


def features_for_tool(tool: ToolSpec, *, target: str, audio_gui: bool, tls: str) -> list[str]:
    features: list[str] = []
    if tool.has_cli:
        features.append("cli")
    if tool.has_audio_gui and audio_gui:
        features.append("audio")
        # Android command-line bundles have no Activity for the desktop windowing backend.
        if "-android" not in target:
            features.append("gui")
    features.extend(tool.extra_features)
    if tool.has_tls:
        if tls == "aws-lc-rs":
            features.append("tls-rustls-aws-lc-rs")
        elif tls == "ring":
            features.append("tls-rustls-ring")
        elif tls != "none":
            raise ValueError(f"unsupported tls backend: {tls}")
    return features


def uses_default_features(*, target: str, audio_gui: bool, tls: str) -> bool:
    return not is_wasm_target(target) and "-android" not in target and audio_gui and tls == "aws-lc-rs"


def build_command(
    *,
    build_tool: str,
    target: str,
    audio_gui: bool,
    tls: str,
    profile: str = "release",
) -> list[str]:
    selected_tools = tools_for_target(target)
    cmd = [build_tool, "build", "--locked", "--target", target]
    if profile == "release":
        cmd.append("--release")
    else:
        cmd.extend(["--profile", profile])

    for tool in selected_tools:
        cmd.extend(["--package", tool.package])
    cmd.append("--bins")

    if not uses_default_features(target=target, audio_gui=audio_gui, tls=tls):
        cmd.append("--no-default-features")
        qualified: list[str] = []
        for tool in selected_tools:
            for feature in features_for_tool(tool, target=target, audio_gui=audio_gui, tls=tls):
                qualified.append(f"{tool.package}/{feature}")
        if qualified:
            cmd.extend(["--features", ",".join(qualified)])

    return cmd


def java_verify_args(*, target: str, audio_gui: bool, tls: str) -> list[str]:
    args = ["--launcher-target", target]
    if uses_default_features(target=target, audio_gui=audio_gui, tls=tls):
        return args
    java_spec = next(tool for tool in TOOLS if tool.package == "ristretto_java")
    feats = features_for_tool(java_spec, target=target, audio_gui=audio_gui, tls=tls)
    args.append("--no-default-features")
    if feats:
        args.extend(["--features", ",".join(feats)])
    return args


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while chunk := handle.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def write_checksum_file(archive_path: Path) -> Path:
    digest = sha256_file(archive_path)
    checksum_path = archive_path.with_name(f"{archive_path.name}.sha256")
    checksum_path.write_text(f"{digest}  {archive_path.name}\n", encoding="utf-8")
    return checksum_path


def package_archive(
    *,
    repo_root: Path,
    binary_dir: Path,
    target: str,
    output_dir: Path,
) -> tuple[Path, Path]:
    selected_tools = tools_for_target(target)
    ext = binary_extension(target)
    prefix = f"ristretto-{target}"

    entries: list[tuple[Path, str, bool]] = []
    missing: list[Path] = []
    for tool in selected_tools:
        binary_path = binary_dir / f"{tool.binary}{ext}"
        if not binary_path.is_file():
            missing.append(binary_path)
        entries.append((binary_path, f"{prefix}/bin/{binary_path.name}", True))

    for doc_name in ARCHIVE_DOCS:
        doc_path = repo_root / doc_name
        if not doc_path.is_file():
            missing.append(doc_path)
        entries.append((doc_path, f"{prefix}/{doc_name}", False))

    if missing:
        formatted = "\n".join(f"  - {path}" for path in missing)
        raise FileNotFoundError(f"missing required bundle files:\n{formatted}")

    entries.sort(key=lambda item: item[1])
    output_dir.mkdir(parents=True, exist_ok=True)
    archive_path = output_dir / archive_filename(target)

    if is_windows_target(target):
        with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
            for source_path, arcname, is_executable in entries:
                info = zipfile.ZipInfo(filename=arcname, date_time=DETERMINISTIC_ZIP_TIME)
                info.compress_type = zipfile.ZIP_DEFLATED
                mode = 0o100755 if is_executable else 0o100644
                info.external_attr = mode << 16
                zf.writestr(info, source_path.read_bytes())
    else:
        with tarfile.open(archive_path, "w:xz") as tf:
            for source_path, arcname, is_executable in entries:
                tarinfo = tf.gettarinfo(str(source_path), arcname=arcname)
                tarinfo.uid = 0
                tarinfo.gid = 0
                tarinfo.uname = ""
                tarinfo.gname = ""
                tarinfo.mtime = DETERMINISTIC_MTIME
                tarinfo.mode = 0o755 if is_executable else 0o644
                with source_path.open("rb") as source:
                    tf.addfile(tarinfo, source)

    checksum_path = write_checksum_file(archive_path)
    return archive_path, checksum_path


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", required=True, help="Rust target triple")
    parser.add_argument(
        "--build-tool",
        choices=("cargo", "cross"),
        default="cargo",
        help="Build driver to invoke (default: cargo)",
    )
    parser.add_argument(
        "--audio-gui",
        action="store_true",
        default=False,
        help="Enable audio and GUI features on desktop-capable tools",
    )
    parser.add_argument(
        "--tls",
        choices=("aws-lc-rs", "ring", "none"),
        default="aws-lc-rs",
        help="TLS backend feature to enable (default: aws-lc-rs)",
    )
    parser.add_argument(
        "--profile",
        default="release",
        help="Cargo profile to build (default: release)",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("target/ristretto-bundles"),
        help="Directory to write the archive and .sha256 file",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Package already-built binaries without invoking cargo/cross",
    )
    parser.add_argument(
        "--skip-archive",
        action="store_true",
        help="Verify built binaries exist without creating the compressed archive",
    )
    parser.add_argument(
        "--verify-collector",
        action="store_true",
        help="Run benchmarks/gc/release/verify_alpha_heap.py before building",
    )
    parser.add_argument(
        "--print-plan",
        action="store_true",
        help="Print the resolved build command and expected outputs as JSON without building",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    repo_root = Path(__file__).resolve().parents[2]
    cmd = build_command(
        build_tool=args.build_tool,
        target=args.target,
        audio_gui=args.audio_gui,
        tls=args.tls,
        profile=args.profile,
    )
    verify_cmd = [
        sys.executable,
        str(repo_root / "benchmarks/gc/release/verify_alpha_heap.py"),
        *java_verify_args(target=args.target, audio_gui=args.audio_gui, tls=args.tls),
    ]

    if args.print_plan:
        payload = {
            "target": args.target,
            "archive": archive_filename(args.target),
            "checksum": f"{archive_filename(args.target)}.sha256",
            "tools": [tool.binary for tool in tools_for_target(args.target)],
            "build_command": cmd,
            "verify_command": verify_cmd,
        }
        print(json.dumps(payload, indent=2))
        return 0

    if args.verify_collector:
        print("Running:", " ".join(verify_cmd), flush=True)
        subprocess.run(verify_cmd, cwd=repo_root, check=True)

    if not args.skip_build:
        print("Running:", " ".join(cmd), flush=True)
        subprocess.run(cmd, cwd=repo_root, check=True)

    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(repo_root / "target")))
    profile_dir = "debug" if args.profile == "dev" else args.profile
    binary_dir = target_dir / args.target / profile_dir

    if args.skip_archive:
        ext = binary_extension(args.target)
        missing = [
            binary_dir / f"{tool.binary}{ext}"
            for tool in tools_for_target(args.target)
            if not (binary_dir / f"{tool.binary}{ext}").is_file()
        ]
        if missing:
            formatted = "\n".join(f"  - {path}" for path in missing)
            raise FileNotFoundError(f"missing required binaries:\n{formatted}")
        print(f"Verified {len(tools_for_target(args.target))} binaries in {binary_dir}")
        return 0

    archive_path, checksum_path = package_archive(
        repo_root=repo_root,
        binary_dir=binary_dir,
        target=args.target,
        output_dir=args.output_dir,
    )
    print(f"Packaged {archive_path} ({archive_path.stat().st_size} bytes)")
    print(f"Checksum {checksum_path}: {checksum_path.read_text(encoding='utf-8').strip()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
