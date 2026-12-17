"""Check benchmark inputs without timing a full JDK build."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import run_openjdk_comparison as benchmark


class BenchmarkInputs(unittest.TestCase):
    def test_anonymous_switch_user_is_required_but_synthetic_holder_is_optional(self):
        try:
            jdk = benchmark.find_openjdk_25_home()
        except RuntimeError as error:
            self.skipTest(str(error))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            reference = root / "jdk"
            candidate = root / "candidate"
            source = root / "Foo.java"
            source.write_text("""
                class Foo {
                    static Thread.State state;
                    static Runnable task = new Runnable() {
                        public void run() {
                            switch (state) { case NEW: System.out.print("new"); break; }
                        }
                    };
                }""", encoding="utf-8")
            subprocess.run(
                [jdk / "bin" / f"javac{benchmark.EXE}", "-d", reference, source],
                cwd=root, check=True,
            )
            shutil.copytree(reference, candidate)
            self.assertIn(b"$SwitchMap$", (candidate / "Foo$1.class").read_bytes())
            (candidate / "Foo$2.class").unlink()
            self.assertTrue(benchmark.verify_corpus_outputs(reference, candidate)["output_verified"])
            (candidate / "Foo$1.class").unlink()
            result = benchmark.verify_corpus_outputs(reference, candidate)
            self.assertFalse(result["output_verified"])
            self.assertEqual(result["missing_required"], ["Foo$1.class"])

    def test_pins_backend_and_version(self):
        stripped_vars = {
            "RUST_LOG": "debug",
            "RISTRETTO_LOG": "trace",
            "CLASSPATH": "/some/extra.jar",
            "JDK_JAVAC_OPTIONS": "--release 11",
            "RISTRETTO_ERROR_FORMAT": "annotated",
            "RISTRETTO_JDK_HOME": "/wrong/jdk",
            "RISTRETTO_JDKS_DIR": "/wrong/jdks",
        }
        with (
            patch.dict(
                os.environ,
                RISTRETTO_JAVAC_BACKEND="openjdk",
                JAVA_VERSION="17",
                **stripped_vars,
            ),
            patch("sys.argv", ["bench"]),
            patch.object(benchmark, "find_openjdk_25_home", return_value=Path("jdk25")),
            patch.object(benchmark, "build_ristretto_javac", return_value=Path(__file__)),
            patch.object(benchmark, "bench_hello_world", side_effect=StopIteration) as hello,
            self.assertRaises(StopIteration),
        ):
            benchmark.main()
        env = hello.call_args.args[2]
        self.assertEqual(env["RISTRETTO_JAVAC_BACKEND"], "ristretto")
        self.assertEqual(env["JAVA_VERSION"], "25")
        self.assertEqual(env["JAVA_HOME"], "jdk25")
        self.assertEqual(env["RISTRETTO_JDK_25_HOME"], "jdk25")
        for key in stripped_vars:
            self.assertNotIn(key, env)

    def test_validates_run_counts(self):
        for argv in (
            ["bench", "--hello-runs", "0"],
            ["bench", "--corpus-runs", "0"],
            ["bench", "--corpus-warmup", "-1"],
        ):
            with (
                patch("sys.argv", argv),
                self.assertRaises(SystemExit) as ctx,
            ):
                benchmark.main()
            self.assertEqual(ctx.exception.code, 2)

    def test_platform_dir_and_numeric_version_ordering(self):
        with (
            patch.object(benchmark.platform, "system", return_value="Windows"),
            patch.object(benchmark.platform, "machine", return_value="ARM64"),
        ):
            self.assertEqual(benchmark.host_ristretto_platform(), "windows-x64")
        self.assertGreater(
            benchmark.version_sort_key("25.0.10.1.1"),
            benchmark.version_sort_key("25.0.9.1.1"),
        )

    def test_compare_corpus_bytecode_sizes_skips_corrupt_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            out_jdk = root / "jdk"
            out_ris = root / "ris"
            out_jdk.mkdir()
            out_ris.mkdir()
            (out_jdk / "Broken.class").write_bytes(b"not a classfile")
            (out_ris / "Broken.class").write_bytes(b"also corrupt")
            metrics = benchmark.compare_corpus_bytecode_sizes(out_jdk, out_ris)
            self.assertEqual(metrics["matched_classes"], 0)
            self.assertEqual(metrics["skipped_corrupt_classes"], 1)

    def test_corpus_argfile_quotes_paths_with_spaces(self):
        def inspect(args, out_dir, env, **kwargs):
            source = Path(args[2]) / "module/p/Test.java"
            self.assertTrue(source.is_file())
            content = Path(args[-1][1:]).read_text(encoding="utf-8")
            self.assertEqual(content, f'"{source.as_posix()}"\n')
            raise StopIteration

        self.run_corpus(inspect)

    def test_deeply_nested_class_paths_can_be_verified_and_cleaned_up(self):
        def inspect(args, out_dir, env, **kwargs):
            self.assertTrue(Path(args[2]).is_dir())
            out_dir.mkdir()
            self.assertTrue(Path(args[4]).samefile(out_dir))
            nested = out_dir / ("package" * 16) / ("Nested" * 20 + ".class")
            nested.parent.mkdir()
            nested.write_bytes(benchmark.CLASSFILE_MAGIC + bytes.fromhex("000000450001"))
            self.assertTrue(benchmark.is_valid_classfile_header(nested))
            raise StopIteration

        self.run_corpus(inspect)

    def run_corpus(self, inspect):
        with tempfile.TemporaryDirectory(prefix="user with spaces ") as tmp:
            home = Path(tmp)
            (home / "lib").mkdir()
            with zipfile.ZipFile(home / "lib/src.zip", "w") as archive:
                archive.writestr("module/p/Test.java", "class Test {}")
            with (
                patch.object(tempfile, "tempdir", tmp),
                patch.object(benchmark, "collect_jmod_runtime_classes", return_value=None),
                patch.object(benchmark, "time_command", side_effect=inspect),
                self.assertRaises(StopIteration),
            ):
                benchmark.bench_jdk_runtime(home, Path("javac"), {}, 0, 1)
            self.assertEqual(list(home.iterdir()), [home / "lib"])
