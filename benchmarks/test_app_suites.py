#!/usr/bin/env python3
"""Unit tests for DaCapo, Renaissance, and JMH benchmark harnesses, SVG charts, and Markdown reports."""
from __future__ import annotations

import json
from pathlib import Path
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

BENCH_ROOT = Path(__file__).resolve().parent
if str(BENCH_ROOT) not in sys.path:
    sys.path.insert(0, str(BENCH_ROOT))
for sub in ("dacapo", "renaissance", "jmh"):
    sub_path = str(BENCH_ROOT / sub)
    if sub_path not in sys.path:
        sys.path.insert(0, sub_path)

import plot_app_suites as plotter  # noqa: E402
import render_app_performance_md as app_md  # noqa: E402
import run_dacapo as dacapo  # noqa: E402
import run_jmh as jmh  # noqa: E402
import run_renaissance as renaissance  # noqa: E402
import suite_utils  # noqa: E402


def _make_dacapo_dataset() -> dict[str, object]:
    workloads = ["avrora", "lusearch", "sunflow"]
    runtimes = ["ristretto-jit", "openjdk-c2", "openjdk-c1"]
    # avrora: Ristretto 200ms vs C2 100ms -> 50%
    # lusearch: Ristretto 100ms vs C2 100ms -> 100%
    # sunflow: Ristretto fails -> excluded from geomean (measured=2/3)
    # geomean(50, 100) = sqrt(5000) = 70.71%
    records = []
    for rep in range(3):
        jitter = (rep - 1) * 2.0
        records.extend([
            {"repeat": rep, "workload": "avrora", "runtime": "ristretto-jit", "ok": True, "median_ms": 200.0 + jitter, "peak_rss_bytes": 240 * 1024 * 1024},
            {"repeat": rep, "workload": "avrora", "runtime": "openjdk-c2", "ok": True, "median_ms": 100.0 + jitter, "peak_rss_bytes": 180 * 1024 * 1024},
            {"repeat": rep, "workload": "avrora", "runtime": "openjdk-c1", "ok": True, "median_ms": 250.0 + jitter, "peak_rss_bytes": 160 * 1024 * 1024},
            {"repeat": rep, "workload": "lusearch", "runtime": "ristretto-jit", "ok": True, "median_ms": 100.0 + jitter, "peak_rss_bytes": 260 * 1024 * 1024},
            {"repeat": rep, "workload": "lusearch", "runtime": "openjdk-c2", "ok": True, "median_ms": 100.0 + jitter, "peak_rss_bytes": 200 * 1024 * 1024},
            {"repeat": rep, "workload": "lusearch", "runtime": "openjdk-c1", "ok": True, "median_ms": 200.0 + jitter, "peak_rss_bytes": 180 * 1024 * 1024},
            {"repeat": rep, "workload": "sunflow", "runtime": "ristretto-jit", "ok": False, "median_ms": None, "peak_rss_bytes": None},
            {"repeat": rep, "workload": "sunflow", "runtime": "openjdk-c2", "ok": True, "median_ms": 150.0 + jitter, "peak_rss_bytes": 210 * 1024 * 1024},
            {"repeat": rep, "workload": "sunflow", "runtime": "openjdk-c1", "ok": True, "median_ms": 300.0 + jitter, "peak_rss_bytes": 190 * 1024 * 1024},
        ])
    agg = dacapo.aggregate_dacapo_records(records, runtimes=runtimes, workloads=workloads)
    return {
        "schema_version": 1,
        "suite": "dacapo",
        "version": dacapo.DACAPO_VERSION,
        "java_version": "25",
        "size": "default",
        "iterations": 5,
        "repeats": 3,
        "heap_mib": 1024,
        "baseline_runtime": "openjdk-c2",
        "runtimes": runtimes,
        "workloads": workloads,
        "environment": {"cpu": "Test CPU", "os": "Linux-x86_64", "heap_mib": 1024},
        "failures": 3,
        "records": records,
        "groups": agg["groups"],
        "summary_by_runtime": agg["summary_by_runtime"],
    }


def _make_renaissance_dataset() -> dict[str, object]:
    workloads = ["fj-kmeans", "scrabble"]
    runtimes = ["ristretto-jit", "openjdk-c2", "openjdk-c1"]
    # fj-kmeans: 400 vs 200 -> 50%; scrabble: 200 vs 160 -> 80%
    # geomean(50, 80) = sqrt(4000) = 63.25%
    records = []
    for rep in range(3):
        records.extend([
            {"repeat": rep, "workload": "fj-kmeans", "runtime": "ristretto-jit", "ok": True, "steady_median_ms": 400.0, "peak_rss_bytes": 320 * 1024 * 1024},
            {"repeat": rep, "workload": "fj-kmeans", "runtime": "openjdk-c2", "ok": True, "steady_median_ms": 200.0, "peak_rss_bytes": 240 * 1024 * 1024},
            {"repeat": rep, "workload": "fj-kmeans", "runtime": "openjdk-c1", "ok": True, "steady_median_ms": 500.0, "peak_rss_bytes": 220 * 1024 * 1024},
            {"repeat": rep, "workload": "scrabble", "runtime": "ristretto-jit", "ok": True, "steady_median_ms": 200.0, "peak_rss_bytes": 280 * 1024 * 1024},
            {"repeat": rep, "workload": "scrabble", "runtime": "openjdk-c2", "ok": True, "steady_median_ms": 160.0, "peak_rss_bytes": 210 * 1024 * 1024},
            {"repeat": rep, "workload": "scrabble", "runtime": "openjdk-c1", "ok": True, "steady_median_ms": 320.0, "peak_rss_bytes": 200 * 1024 * 1024},
        ])
    agg = renaissance.aggregate_renaissance_records(records, runtimes=runtimes, workloads=workloads)
    return {
        "schema_version": 1,
        "suite": "renaissance",
        "version": renaissance.RENAISSANCE_VERSION,
        "java_version": "25",
        "repetitions": 6,
        "repeats": 3,
        "heap_mib": 1024,
        "baseline_runtime": "openjdk-c2",
        "runtimes": runtimes,
        "workloads": workloads,
        "environment": {"cpu": "Test CPU", "os": "Linux-x86_64", "heap_mib": 1024},
        "failures": 0,
        "records": records,
        "groups": agg["groups"],
        "summary_by_runtime": agg["summary_by_runtime"],
    }


def _make_jmh_dataset() -> dict[str, object]:
    r_data = [
        {"benchmark": "dev.ristretto.bench.RuntimePrimitivesBench.methodHandleInvokeExact", "primaryMetric": {"score": 20.0, "scoreUnit": "ns/op"}},
        {"benchmark": "dev.ristretto.bench.RuntimePrimitivesBench.regexFindCount", "primaryMetric": {"score": 100.0, "scoreUnit": "ns/op"}},
        {"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 200.0, "scoreUnit": "ns/op"}},
    ]
    o_data = [
        {"benchmark": "dev.ristretto.bench.RuntimePrimitivesBench.methodHandleInvokeExact", "primaryMetric": {"score": 10.0, "scoreUnit": "ns/op"}},
        {"benchmark": "dev.ristretto.bench.RuntimePrimitivesBench.regexFindCount", "primaryMetric": {"score": 100.0, "scoreUnit": "ns/op"}},
        {"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 100.0, "scoreUnit": "ns/op"}},
    ]
    c1_data = [
        {"benchmark": "dev.ristretto.bench.RuntimePrimitivesBench.methodHandleInvokeExact", "primaryMetric": {"score": 25.0, "scoreUnit": "ns/op"}},
        {"benchmark": "dev.ristretto.bench.RuntimePrimitivesBench.regexFindCount", "primaryMetric": {"score": 125.0, "scoreUnit": "ns/op"}},
        {"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 250.0, "scoreUnit": "ns/op"}},
    ]
    rows = jmh.compare_jmh_results(r_data, o_data, openjdk_c1_data=c1_data)
    cat_sum = jmh.summarize_jmh_categories(rows)
    return {
        "schema_version": 1,
        "suite": "jmh",
        "java_version": "25",
        "heap_mib": 512,
        "forks": 1,
        "warmup_iters": 2,
        "measure_iters": 4,
        "environment": {"cpu": "Test CPU", "os": "Linux-x86_64", "heap_mib": 512},
        "results": rows,
        "category_summary": cat_sum,
    }


class AppBenchHarnessTests(unittest.TestCase):
    def test_dacapo_parser_and_bmf(self) -> None:
        out = (
            "===== DaCapo 23.11-MR2-chopin lusearch completed warmup 1 in 980 msec =====\n"
            "===== DaCapo 23.11-MR2-chopin lusearch PASSED in 420 msec =====\n"
        )
        parsed = dacapo.parse_dacapo_output(out)
        self.assertTrue(parsed["passed"])
        self.assertEqual(parsed["warmup_ms"], [980])
        self.assertEqual(parsed["median_ms"], 420.0)
        bmf = dacapo.to_bencher_bmf([{"workload": "lusearch", "runtime": "ristretto-jit", "ok": True, "median_ms": 420.0}])
        self.assertEqual(bmf["dacapo/lusearch"]["latency"]["value"], 420.0)

    def test_dacapo_multifork_aggregation_geomean_and_svg(self) -> None:
        ds = _make_dacapo_dataset()
        r_sum = ds["summary_by_runtime"]["ristretto-jit"]  # type: ignore[index]
        self.assertAlmostEqual(r_sum["suite_geomean_pct"], 70.71, places=2)
        self.assertEqual(r_sum["workloads_measured"], 2)
        self.assertEqual(r_sum["workloads_total"], 3)
        self.assertAlmostEqual(r_sum["median_peak_rss_mib"], 250.0, places=1)

        bmf = dacapo.to_bencher_bmf(ds)
        self.assertEqual(bmf["dacapo/avrora"]["latency"]["value"], 200.0)
        self.assertAlmostEqual(bmf["dacapo/suite_geomean_pct_of_baseline"]["throughput"]["value"], 70.71, places=2)

        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)
            manifest = plotter.render_suite_charts(ds, out_dir)
            self.assertIn("dacapo_normalized_vs_c2.svg", manifest)
            self.assertIn("dacapo_memory_peak_rss.svg", manifest)
            for fname in manifest:
                svg_bytes = (out_dir / fname).read_bytes()
                root = ET.fromstring(svg_bytes)
                self.assertTrue(root.tag.endswith("svg"))
            norm_svg = (out_dir / "dacapo_normalized_vs_c2.svg").read_text(encoding="utf-8")
            self.assertIn("DaCapo Chopin Geomean", norm_svg)
            self.assertIn("2/3 workloads", norm_svg)
            self.assertIn("n/a", norm_svg)

    def test_renaissance_parser_and_bmf(self) -> None:
        out = (
            "====== fj-kmeans (concurrency) [default], iteration 0 completed (1200.5 ms) ======\n"
            "====== fj-kmeans (concurrency) [default], iteration 1 completed (900.0 ms) ======\n"
            "====== fj-kmeans (concurrency), iteration 2 completed (800.0 ms) ======\n"
            "====== fj-kmeans (concurrency), iteration 3 completed (820.0 ms) ======\n"
        )
        parsed = renaissance.parse_renaissance_output(out)
        self.assertTrue(parsed["passed"])
        self.assertEqual(parsed["steady_median_ms"], 810.0)
        bmf = renaissance.to_bencher_bmf([{"workload": "fj-kmeans", "runtime": "ristretto-jit", "ok": True, "steady_median_ms": 810.0}])
        self.assertEqual(bmf["renaissance/fj-kmeans"]["latency"]["value"], 810.0)

    def test_renaissance_multifork_aggregation_geomean_and_svg(self) -> None:
        ds = _make_renaissance_dataset()
        r_sum = ds["summary_by_runtime"]["ristretto-jit"]  # type: ignore[index]
        self.assertAlmostEqual(r_sum["suite_geomean_pct"], 63.25, places=2)
        self.assertEqual(r_sum["workloads_measured"], 2)
        self.assertEqual(r_sum["workloads_total"], 2)

        bmf = renaissance.to_bencher_bmf(ds)
        self.assertEqual(bmf["renaissance/fj-kmeans"]["latency"]["value"], 400.0)
        self.assertAlmostEqual(bmf["renaissance/suite_geomean_pct_of_baseline"]["throughput"]["value"], 63.25, places=2)

        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)
            manifest = plotter.render_suite_charts(ds, out_dir)
            self.assertIn("renaissance_normalized_vs_c2.svg", manifest)
            self.assertIn("renaissance_memory_peak_rss.svg", manifest)
            for fname in manifest:
                root = ET.fromstring((out_dir / fname).read_bytes())
                self.assertTrue(root.tag.endswith("svg"))

    def test_jmh_comparison_categories_and_svg(self) -> None:
        r = [{"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 200.0, "scoreUnit": "ns/op"}}]
        o = [{"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 100.0, "scoreUnit": "ns/op"}}]
        rows = jmh.compare_jmh_results(r, o)
        self.assertEqual(rows[0]["pct_of_openjdk"], 50.0)
        self.assertEqual(rows[0]["category"], "vector-api")
        bmf = jmh.to_bencher_bmf(rows)
        self.assertEqual(bmf["jmh/VectorApiBench.vectorApiDotProduct"]["latency"]["value"], 200.0)

        cmd8 = jmh.build_jmh_command(
            java_bin=Path("/bin/java"),
            jar=Path("/b.jar"),
            result_json=Path("/out.json"),
            pattern="dev.ristretto.bench.",
            forks=1,
            warmup_iters=1,
            measure_iters=1,
            heap_mib=256,
            java_version="8",
        )
        self.assertNotIn("--add-modules", cmd8)
        self.assertNotIn("--enable-native-access=ALL-UNNAMED", cmd8)
        cmd25 = jmh.build_jmh_command(
            java_bin=Path("/bin/java"),
            jar=Path("/b.jar"),
            result_json=Path("/out.json"),
            pattern="dev.ristretto.bench.",
            forks=1,
            warmup_iters=1,
            measure_iters=1,
            heap_mib=256,
            java_version="25",
        )
        self.assertIn("--add-modules", cmd25)
        self.assertIn("--enable-native-access=ALL-UNNAMED", cmd25)
        self.assertIn("-jvm", cmd25)
        self.assertEqual(cmd25[cmd25.index("-jvm") + 1], "/bin/java")
        self.assertIn("-jvmArgs", cmd25)

        # Verify execute_process enforces timeout even when a child writes partial output and stalls.
        stalled = suite_utils.execute_process(
            [sys.executable, "-c", "import sys, time; sys.stdout.write('hi'); sys.stdout.flush(); time.sleep(10)"],
            timeout=1,
        )
        self.assertTrue(stalled["timed_out"])
        self.assertEqual(stalled["stdout"], "hi")

        ds = _make_jmh_dataset()
        cat_sum = ds["category_summary"]  # type: ignore[assignment]
        self.assertAlmostEqual(cat_sum["runtime-primitives"]["geomean_pct"], 70.71, places=2)  # type: ignore[index]
        self.assertAlmostEqual(cat_sum["vector-api"]["geomean_pct"], 50.0, places=2)  # type: ignore[index]
        # Verify no pooled cross-version overall geomean is emitted.
        self.assertNotIn("overall_geomean_pct", ds)
        self.assertNotIn("overall", cat_sum)  # type: ignore[operator]

        full_bmf = jmh.to_bencher_bmf(ds)
        self.assertAlmostEqual(full_bmf["jmh/runtime-primitives/geomean_pct_of_openjdk"]["throughput"]["value"], 70.71, places=2)
        self.assertAlmostEqual(full_bmf["jmh/vector-api/geomean_pct_of_openjdk"]["throughput"]["value"], 50.0, places=2)

        with tempfile.TemporaryDirectory() as td:
            out_dir = Path(td)
            manifest = plotter.render_suite_charts(ds, out_dir)
            self.assertIn("jmh_subsystem_vs_c2.svg", manifest)
            svg_text = (out_dir / "jmh_subsystem_vs_c2.svg").read_text(encoding="utf-8")
            root = ET.fromstring(svg_text.encode("utf-8"))
            self.assertTrue(root.tag.endswith("svg"))
            self.assertIn("Runtime Primitives (Java 8+)", svg_text)
            self.assertIn("Vector API SIMD (Java 17+)", svg_text)
            self.assertIn("Category Geomean", svg_text)
            self.assertNotIn("Overall Geomean", svg_text)

    def test_suite_overview_chart_and_markdown_report(self) -> None:
        std_data = json.loads((BENCH_ROOT / "standard" / "results" / "native_results.json").read_text(encoding="utf-8"))
        dac_data = _make_dacapo_dataset()
        ren_data = _make_renaissance_dataset()
        jmh_data = _make_jmh_dataset()

        with tempfile.TemporaryDirectory() as td:
            td_path = Path(td)
            std_json = td_path / "std.json"
            dac_json = td_path / "dac.json"
            ren_json = td_path / "ren.json"
            jmh_json = td_path / "jmh.json"
            graphs_dir = td_path / "graphs"
            md_out = td_path / "PERFORMANCE.md"

            std_json.write_text(json.dumps(std_data), encoding="utf-8")
            dac_json.write_text(json.dumps(dac_data), encoding="utf-8")
            ren_json.write_text(json.dumps(ren_data), encoding="utf-8")
            jmh_json.write_text(json.dumps(jmh_data), encoding="utf-8")

            rc = plotter.main([
                "--standard", str(std_json),
                "--dacapo", str(dac_json),
                "--renaissance", str(ren_json),
                "--jmh", str(jmh_json),
                "--output", str(graphs_dir),
            ])
            self.assertEqual(rc, 0)
            ov_path = graphs_dir / "suite_overview.svg"
            self.assertTrue(ov_path.is_file())
            ov_text = ov_path.read_text(encoding="utf-8")
            root = ET.fromstring(ov_text.encode("utf-8"))
            self.assertTrue(root.tag.endswith("svg"))
            self.assertIn("AWFY Micro (9)", ov_text)
            self.assertIn("SciMark 2.0 (5)", ov_text)
            self.assertIn("DaCapo (2)", ov_text)
            self.assertIn("Renaissance (2)", ov_text)
            self.assertNotIn("Overall Geomean", ov_text)

            rc_md = app_md.main([
                "--dacapo", str(dac_json),
                "--renaissance", str(ren_json),
                "--jmh", str(jmh_json),
                "--include-overview",
                "--graphs-rel", "graphs",
                "--output", str(md_out),
            ])
            self.assertEqual(rc_md, 0)
            md_text = md_out.read_text(encoding="utf-8")
            self.assertIn("DaCapo Chopin Geomean (2/3)", md_text)
            self.assertIn("Renaissance Geomean (2/2)", md_text)
            self.assertIn("Category Geomean", md_text)
            self.assertIn("graphs/suite_overview.svg", md_text)
            self.assertNotIn("Overall Geomean", md_text)


if __name__ == "__main__":
    unittest.main()
