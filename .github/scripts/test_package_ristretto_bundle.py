#!/usr/bin/env python3
"""Unit tests for unified Ristretto bundle packaging, installers, and Homebrew formulas."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import zipfile

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import package_ristretto_bundle as pkg
import render_release_installers as render


class PackageBundleTests(unittest.TestCase):
    repo_root = Path(__file__).resolve().parents[2]

    def test_tool_catalog_matches_workspace_cli_crates(self) -> None:
        workspace = tomllib.loads((self.repo_root / "Cargo.toml").read_text(encoding="utf-8"))
        discovered: dict[str, list[str]] = {}
        for member in workspace["workspace"]["default-members"]:
            manifest = tomllib.loads((self.repo_root / member / "Cargo.toml").read_text(encoding="utf-8"))
            bins = [entry["name"] for entry in manifest.get("bin", [])]
            if bins:
                discovered[manifest["package"]["name"]] = bins

        configured = {tool.package: [tool.binary] for tool in pkg.TOOLS}
        self.assertEqual(configured, discovered)
        self.assertEqual(len(pkg.TOOLS), 20)

    def test_wasm_targets_omit_native_only_lsp_and_use_wasm_ext(self) -> None:
        wasm_tools = [t.binary for t in pkg.tools_for_target("wasm32-wasip3")]
        self.assertEqual(len(wasm_tools), 19)
        self.assertNotIn("ristretto-lsp", wasm_tools)
        self.assertIn("java", wasm_tools)
        self.assertEqual(pkg.binary_extension("wasm32-wasip3"), ".wasm")
        self.assertEqual(pkg.archive_filename("wasm32-wasip3"), "ristretto-wasm32-wasip3.tar.xz")

    def test_native_default_build_command_uses_single_workspace_invocation(self) -> None:
        cmd = pkg.build_command(
            build_tool="cargo",
            target="aarch64-apple-darwin",
            audio_gui=True,
            tls="aws-lc-rs",
        )
        self.assertEqual(cmd[:5], ["cargo", "build", "--locked", "--target", "aarch64-apple-darwin"])
        self.assertIn("--release", cmd)
        self.assertIn("--bins", cmd)
        self.assertNotIn("--no-default-features", cmd)
        self.assertEqual(cmd.count("--package"), 20)

    def test_cross_build_command_selects_ring_and_disables_defaults(self) -> None:
        cmd = pkg.build_command(
            build_tool="cross",
            target="x86_64-unknown-linux-musl",
            audio_gui=False,
            tls="ring",
        )
        self.assertEqual(cmd[0], "cross")
        self.assertIn("--no-default-features", cmd)
        features_idx = cmd.index("--features")
        features = set(cmd[features_idx + 1].split(","))
        self.assertIn("ristretto_java/tls-rustls-ring", features)
        self.assertIn("ristretto_java/mimalloc", features)
        self.assertNotIn("ristretto_java/audio", features)
        self.assertNotIn("ristretto_java/gui", features)
        self.assertIn("ristretto_javac/ristretto", features)
        self.assertIn("ristretto_javac/openjdk", features)
        self.assertIn("ristretto_javac/mimalloc", features)
        self.assertIn("ristretto_appletviewer/cli", features)
        self.assertIn("ristretto_lsp/cli", features)
        self.assertIn("ristretto_lsp/tls-rustls-ring", features)

    def test_android_bundles_keep_audio_without_desktop_gui(self) -> None:
        for target in ("arm-linux-androideabi", "aarch64-linux-android"):
            cmd = pkg.build_command(build_tool="cross", target=target, audio_gui=True, tls="ring")
            features = set(cmd[cmd.index("--features") + 1].split(","))
            for package in ("ristretto_appletviewer", "ristretto_java", "ristretto_javaws"):
                self.assertIn(f"{package}/audio", features)
                self.assertNotIn(f"{package}/gui", features)
            args = pkg.java_verify_args(target=target, audio_gui=True, tls="ring")
            self.assertEqual(args[-1], "audio,mimalloc,tls-rustls-ring")

    def test_cross_audio_target_keeps_audio_gui_with_ring(self) -> None:
        cmd = pkg.build_command(
            build_tool="cross",
            target="riscv64gc-unknown-linux-gnu",
            audio_gui=True,
            tls="ring",
        )
        features = set(cmd[cmd.index("--features") + 1].split(","))
        self.assertIn("ristretto_java/audio", features)
        self.assertIn("ristretto_java/gui", features)
        self.assertIn("ristretto_java/tls-rustls-ring", features)
        self.assertIn("ristretto_appletviewer/audio", features)
        self.assertIn("ristretto_appletviewer/gui", features)
        self.assertIn("ristretto_javaws/audio", features)
        self.assertIn("ristretto_javaws/gui", features)

    def test_package_unix_and_windows_archives_and_checksums(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bins"
            bin_dir.mkdir()
            for tool in pkg.TOOLS:
                (bin_dir / tool.binary).write_bytes(f"elf-{tool.binary}".encode("utf-8"))
                (bin_dir / f"{tool.binary}.exe").write_bytes(f"pe-{tool.binary}".encode("utf-8"))

            out_dir = root / "out"
            unix_archive, unix_sha = pkg.package_archive(
                repo_root=self.repo_root,
                binary_dir=bin_dir,
                target="aarch64-apple-darwin",
                output_dir=out_dir,
            )
            self.assertEqual(unix_archive.name, "ristretto-aarch64-apple-darwin.tar.xz")
            expected_digest = hashlib.sha256(unix_archive.read_bytes()).hexdigest()
            self.assertEqual(
                unix_sha.read_text(encoding="utf-8"),
                f"{expected_digest}  ristretto-aarch64-apple-darwin.tar.xz\n",
            )
            with tarfile.open(unix_archive, "r:xz") as tf:
                names = tf.getnames()
                self.assertIn("ristretto-aarch64-apple-darwin/bin/java", names)
                self.assertIn("ristretto-aarch64-apple-darwin/bin/ristretto-lsp", names)
                self.assertIn("ristretto-aarch64-apple-darwin/LICENSE-APACHE", names)
                self.assertIn("ristretto-aarch64-apple-darwin/LICENSE-MIT", names)
                self.assertIn("ristretto-aarch64-apple-darwin/README.md", names)
                java_info = tf.getmember("ristretto-aarch64-apple-darwin/bin/java")
                self.assertEqual(java_info.mode, 0o755)

            win_archive, win_sha = pkg.package_archive(
                repo_root=self.repo_root,
                binary_dir=bin_dir,
                target="x86_64-pc-windows-msvc",
                output_dir=out_dir,
            )
            self.assertEqual(win_archive.name, "ristretto-x86_64-pc-windows-msvc.zip")
            win_digest = hashlib.sha256(win_archive.read_bytes()).hexdigest()
            self.assertEqual(
                win_sha.read_text(encoding="utf-8"),
                f"{win_digest}  ristretto-x86_64-pc-windows-msvc.zip\n",
            )
            with zipfile.ZipFile(win_archive, "r") as zf:
                names = set(zf.namelist())
                self.assertIn("ristretto-x86_64-pc-windows-msvc/bin/java.exe", names)
                self.assertIn("ristretto-x86_64-pc-windows-msvc/bin/ristretto-lsp.exe", names)
                self.assertIn("ristretto-x86_64-pc-windows-msvc/README.md", names)


class InstallerAndHomebrewTests(unittest.TestCase):
    repo_root = Path(__file__).resolve().parents[2]

    def test_render_installers_and_tap_formula(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            checksum_dir = root / "checksums"
            checksum_dir.mkdir()
            for idx, target in enumerate(render.HOMEBREW_TARGETS, start=1):
                digest = f"{idx:x}" * 64
                name = f"ristretto-{target}.tar.xz"
                (checksum_dir / f"{name}.sha256").write_text(f"{digest}  {name}\n", encoding="utf-8")

            installers_out = root / "installers"
            tap_out = root / "tap"
            rc = render.main(
                [
                    "--repo",
                    "theseus-rs/ristretto",
                    "--tag",
                    "v0.38.0",
                    "--checksum-dir",
                    str(checksum_dir),
                    "--installers-out",
                    str(installers_out),
                    "--tap-out",
                    str(tap_out),
                ]
            )
            self.assertEqual(rc, 0)

            sh_path = installers_out / "ristretto-installer.sh"
            ps1_path = installers_out / "ristretto-installer.ps1"
            formula_path = tap_out / "Formula" / "ristretto.rb"
            renames_path = tap_out / "formula_renames.json"

            sh_text = sh_path.read_text(encoding="utf-8")
            self.assertIn("$HOME/.local/bin", sh_text)
            self.assertIn('VERSION="${RISTRETTO_VERSION:-v0.38.0}"', sh_text)
            if shutil.which("sh"):
                subprocess.run(["sh", "-n", str(sh_path)], check=True)

            ps1_text = ps1_path.read_text(encoding="utf-8")
            self.assertIn("ristretto\\bin", ps1_text)
            self.assertIn("v0.38.0", ps1_text)

            formula_text = formula_path.read_text(encoding="utf-8")
            self.assertIn('version "0.38.0"', formula_text)
            self.assertIn("keg_only :shadowed_by_macos", formula_text)
            self.assertIn('conflicts_with "openjdk"', formula_text)
            self.assertIn('bin.install Dir["bin/*"]', formula_text)
            if shutil.which("ruby"):
                subprocess.run(["ruby", "-c", str(formula_path)], check=True, capture_output=True)

            renames = json.loads(renames_path.read_text(encoding="utf-8"))
            self.assertEqual(renames, {"ristretto_java": "ristretto"})

    def test_homebrew_core_formula_matches_tool_catalog_and_syntax(self) -> None:
        core_formula = self.repo_root / "packaging/homebrew/ristretto.rb"
        text = core_formula.read_text(encoding="utf-8")
        self.assertIn("keg_only :shadowed_by_macos", text)
        self.assertIn('depends_on "cmake" => :build', text)
        self.assertIn('depends_on "rust" => :build', text)
        self.assertIn('depends_on "pkgconf" => :build', text)
        self.assertIn('depends_on "alsa-lib"', text)
        self.assertIn('conflicts_with "openjdk"', text)
        self.assertIn('ENV["CARGO_TARGET_DIR"] = buildpath/"target"', text)

        crates_match = re.search(r"cli_crates = %w\[(.*?)\]", text, re.S)
        self.assertIsNotNone(crates_match)
        formula_crates = crates_match.group(1).split()
        self.assertEqual(formula_crates, [tool.package for tool in pkg.TOOLS])

        if shutil.which("ruby"):
            subprocess.run(["ruby", "-c", str(core_formula)], check=True, capture_output=True)

    def test_release_workflow_wiring_and_dist_narrowing(self) -> None:
        dist_cfg = tomllib.loads((self.repo_root / "dist-workspace.toml").read_text(encoding="utf-8"))
        self.assertNotIn("homebrew", dist_cfg["dist"]["installers"])
        self.assertNotIn("publish-jobs", dist_cfg["dist"])
        self.assertNotIn("tap", dist_cfg["dist"])
        self.assertNotIn("post-announce-jobs", dist_cfg["dist"])
        self.assertIn("cmake", dist_cfg["dist"]["dependencies"]["apt"])

        release_yml = (self.repo_root / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("build-ristretto-bundles:", release_yml)
        self.assertIn("build-ristretto-installers:", release_yml)
        self.assertIn("uses: ./.github/workflows/release-bundles.yml", release_yml)
        self.assertIn("legacy=(Formula/ristretto_*.rb)", release_yml)

        bundles_yml = (self.repo_root / ".github/workflows/release-bundles.yml").read_text(encoding="utf-8")
        self.assertEqual(len(re.findall(r"^\s*-\s*\{\s*platform:", bundles_yml, re.M)), 59)

        self.assertFalse((self.repo_root / ".github/workflows/release-post-announce.yml").exists())


if __name__ == "__main__":
    unittest.main()
