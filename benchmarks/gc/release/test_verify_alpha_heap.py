import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / ".github/scripts"))
from collector_graph import check_tree, verify_tree, verify_workspace_tree


class CollectorIdentityTests(unittest.TestCase):
    workspace_gc = "ristretto_gc v0.35.0 (/workspace/ristretto_gc)"
    registry_gc = "ristretto_gc v0.35.0"
    other_checkout = "ristretto_gc v0.35.0 (/other/ristretto_gc)"

    def test_multiple_edges_to_the_workspace_collector(self):
        check_tree(f"{self.workspace_gc}|\n{self.workspace_gc}| (*)", self.workspace_gc)

    def test_graph_must_resolve_exactly_the_workspace_collector(self):
        for graph in ("ristretto_vm v0.35.0|", self.registry_gc + "|",
                      self.other_checkout + "|",
                      f"{self.workspace_gc}|\n{self.registry_gc}|"):
            with self.subTest(graph=graph), self.assertRaises(ValueError):
                check_tree(graph, self.workspace_gc)

    def test_release_launcher_must_resolve_the_collector_with_its_own_features(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name in ("ristretto_gc", "launcher"):
                package = root / name
                (package / "src").mkdir(parents=True)
                (package / "src/lib.rs").touch()
                (package / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "1.0.0"\nedition = "2024"\n')
            manifest = root / "launcher/Cargo.toml"
            with manifest.open("a") as stream:
                stream.write('[features]\ndefault = ["heap"]\nheap = ["dep:ristretto_gc"]\n'
                             '[dependencies]\nristretto_gc = { path = "../ristretto_gc", optional = true }\n')
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=manifest.parent,
                           check=True, capture_output=True)
            expected = f"ristretto_gc v1.0.0 ({root / 'ristretto_gc'})"
            target = "wasm64-unknown-unknown"
            verify_tree(manifest, expected, target=target)
            with self.assertRaisesRegex(ValueError, r"found \[\]"):
                verify_tree(manifest, expected, target=target, feature_args=["--no-default-features"])
            verify_tree(manifest, expected, target=target,
                        feature_args=["--no-default-features", "--features", "heap"])

    def test_workspace_detects_a_second_collector_in_target_specific_dev_dependencies(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            workspace = root / "workspace"
            consumer = workspace / "benchmark"
            primary = workspace / "heap"
            other = root / "alternate"
            for package, name, version in [(consumer, "benchmark", "0.1.0"),
                                           (primary, "ristretto_gc", "1.0.0"),
                                           (other, "ristretto_gc", "0.9.0")]:
                (package / "src").mkdir(parents=True)
                (package / "src/lib.rs").touch()
                (package / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "{version}"\nedition = "2024"\n')
            manifest = workspace / "Cargo.toml"
            manifest.write_text('[workspace]\nmembers = ["heap", "benchmark"]\nresolver = "3"\n')
            expected = f"ristretto_gc v1.0.0 ({primary})"
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=workspace, check=True)
            verify_workspace_tree(manifest, expected)
            with (consumer / "Cargo.toml").open("a") as stream:
                stream.write('''[target.'cfg(target_family = "wasm")'.dev-dependencies]
other = { package = "ristretto_gc", path = "../../alternate" }
''')
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=workspace, check=True)
            with self.assertRaisesRegex(ValueError, "ristretto_gc v0.9.0"):
                verify_workspace_tree(manifest, expected)

    def test_wasi_consumer_cannot_link_a_second_collector(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for member, name, version in [
                ("archive", "ristretto_gc", "1.0.0"), ("other", "ristretto_gc", "0.9.0"),
                ("consumer", "consumer", "1.0.0"),
            ]:
                package = root / member
                (package / "src").mkdir(parents=True)
                (package / "src/lib.rs").touch()
                (package / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "{version}"\nedition = "2024"\n')
            manifest = root / "consumer/Cargo.toml"
            with manifest.open("a") as stream:
                stream.write('[dependencies]\nristretto_gc = { path = "../archive" }\n'
                             "[target.'cfg(target_family = \"wasm\")'.dependencies]\n"
                             'old = { package = "ristretto_gc", path = "../other" }\n')
            subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=manifest.parent,
                           check=True, capture_output=True)
            expected = f"ristretto_gc v1.0.0 ({root / 'archive'})"
            verify_tree(manifest, expected, target="x86_64-unknown-linux-gnu")
            with self.assertRaisesRegex(ValueError, "ristretto_gc v0.9.0"):
                verify_tree(manifest, expected, target="wasm32-wasip2")
            # The external consumer build also inherits the caller's Cargo config.
            config = root / "driver/.cargo"
            config.mkdir(parents=True)
            (config / "config.toml").write_text('[build]\ntarget = "wasm32-wasip2"\n')
            with self.assertRaisesRegex(ValueError, "ristretto_gc v0.9.0"):
                verify_tree(manifest, expected, cargo_cwd=config.parent)
