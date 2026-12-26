#!/usr/bin/env python3
"""Unit tests for all external JVM functional suite runners (jcstress, JSR-166, jtreg, OSS runtime)."""
from __future__ import annotations

from pathlib import Path
import sys
import tempfile
import unittest

EXT_ROOT = Path(__file__).resolve().parent
for sub in ("jcstress", "jsr166", "jtreg", "oss_runtime"):
    sys.path.insert(0, str(EXT_ROOT / sub))

import run_jcstress as jcstress  # noqa: E402
import run_jsr166_tck as jsr166  # noqa: E402
import run_jtreg_subset as jtreg  # noqa: E402
import run_oss_suites as oss  # noqa: E402


class ExternalFunctionalSuitesTests(unittest.TestCase):
    def test_jcstress_parser_and_command(self) -> None:
        ok_out = "[ OK ] org.openjdk.jcstress.tests.volatiles.DekkerTest\nPASSED: 42\nFAILED: 0\n"
        res_ok = jcstress.parse_jcstress_output(ok_out)
        self.assertFalse(res_ok["has_violations"])
        self.assertEqual(res_ok["counts"]["passed"], 42)

        bad_out = "[ FAILED ] org.openjdk.jcstress.tests.volatiles.IRIWTest\nFORBIDDEN: 1\n"
        res_bad = jcstress.parse_jcstress_output(bad_out)
        self.assertTrue(res_bad["has_violations"])
        self.assertEqual(res_bad["counts"]["forbidden"], 1)
        self.assertIn("FAILED:org.openjdk.jcstress.tests.volatiles.IRIWTest", res_bad["failed_tests"])

        cmd = jcstress.build_jcstress_command(
            host_java=Path("/jdk/bin/java"),
            ristretto_java=Path("/ristretto/java"),
            jcstress_jar=Path("/tmp/jcstress.jar"),
            test_filter=jcstress.PRESET_FILTERS["core-jmm"],
            mode="quick",
            jvm_args=["-Xmx512m"],
            results_dir=Path("/tmp/res"),
            cpus=4,
        )
        self.assertIn("-jvm", cmd)
        self.assertIn("/ristretto/java", [p.replace("\\", "/") for p in cmd])
        self.assertIn("-jvmArgs", cmd)
        self.assertNotIn("varhandles", jcstress.resolve_preset_filter("all-smoke", "8"))
        self.assertIn("varhandles", jcstress.resolve_preset_filter("all-smoke", "25"))
        with self.assertRaises(ValueError):
            jcstress.resolve_preset_filter("varhandles", "8")

    def test_jsr166_parser_and_command(self) -> None:
        self.assertEqual(jsr166.parse_junit_output("JUnit version 4.13.2\nOK (2140 tests)\n"), {"tests_run": 2140, "failures": 0})
        self.assertEqual(
            jsr166.parse_junit_output("FAILURES!!!\nTests run: 2140,  Failures: 3\n"),
            {"tests_run": 2140, "failures": 3},
        )
        self.assertEqual(set(jsr166.OPENJDK_LTS_SPECS.keys()), {"8", "11", "17", "21", "25"})
        cmd8 = jsr166.build_tck_command(
            java_bin=Path("/bin/java"),
            classpath=[Path("/classes"), Path("/junit.jar")],
            engine="jit",
            test_class="JSR166TestCase",
            loops=1,
            short_delay_ms=20,
            java_version="8",
        )
        self.assertNotIn("--add-opens", cmd8)
        cmd25 = jsr166.build_tck_command(
            java_bin=Path("/bin/java"),
            classpath=[Path("/classes"), Path("/junit.jar")],
            engine="int",
            test_class="JSR166TestCase",
            loops=2,
            short_delay_ms=30,
            java_version="25",
        )
        self.assertIn("-Xint", cmd25)
        self.assertIn("--add-opens", cmd25)
        self.assertIn("org.junit.runner.JUnitCore", cmd25)

    def test_jtreg_subsets_and_stats_parser(self) -> None:
        manifest = jtreg.load_manifest()
        self.assertEqual(set(manifest["openjdk_repos"].keys()), {"8", "11", "17", "21", "25"})
        subsets = manifest["subsets"]
        self.assertIn("javac-core", subsets)
        self.assertIn("hotspot-runtime", subsets)
        self.assertIn("hotspot-compiler", subsets)
        self.assertIn("virtual-threads", subsets)
        self.assertIn("ffm-foreign", subsets)
        self.assertTrue(all(p.startswith("hotspot/test/") for p in jtreg.resolve_subset_paths(subsets["hotspot-compiler"], "8")))
        self.assertTrue(all(p.startswith("test/hotspot/jtreg/") for p in jtreg.resolve_subset_paths(subsets["hotspot-compiler"], "21")))
        self.assertIn("test/hotspot/jtreg/runtime/HiddenClasses", jtreg.resolve_subset_paths(subsets["hotspot-runtime"], "17"))
        self.assertNotIn("test/hotspot/jtreg/runtime/HiddenClasses", jtreg.resolve_subset_paths(subsets["hotspot-runtime"], "11"))
        with self.assertRaises(ValueError):
            jtreg.resolve_subset_paths(subsets["virtual-threads"], "17")
        self.assertEqual(
            jtreg.parse_jtreg_stats("Test results: passed: 128; failed: 2; error: 1"),
            {"passed": 128, "failed": 2, "error": 1},
        )

    def test_oss_projects_and_surefire_aggregation(self) -> None:
        projects = oss.load_projects()
        names = {p["name"] for p in projects}
        self.assertTrue({"slf4j-api", "gson", "commons-lang", "jackson-databind", "byte-buddy-dep", "netty-buffer", "clojure-core"}.issubset(names))
        j8_names = {p["name"] for p in oss.projects_for_java("8")}
        self.assertIn("slf4j-api", j8_names)
        self.assertIn("commons-lang", j8_names)
        self.assertNotIn("gson", j8_names)
        with tempfile.TemporaryDirectory() as td:
            sf_dir = Path(td) / "target" / "surefire-reports"
            sf_dir.mkdir(parents=True)
            (sf_dir / "TEST-SampleTest.xml").write_text(
                '<testsuite name="SampleTest" tests="15" failures="1" errors="0" skipped="2"/>',
                encoding="utf-8",
            )
            agg = oss.parse_surefire_reports(Path(td))
            self.assertEqual(agg, {"tests": 15, "failures": 1, "errors": 0, "skipped": 2, "suites": 1})


if __name__ == "__main__":
    unittest.main()
