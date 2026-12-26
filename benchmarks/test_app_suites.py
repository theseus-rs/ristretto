#!/usr/bin/env python3
"""Unit tests for DaCapo, Renaissance, and JMH benchmark harnesses."""
from __future__ import annotations

from pathlib import Path
import sys
import unittest

BENCH_ROOT = Path(__file__).resolve().parent
for sub in ("dacapo", "renaissance", "jmh"):
    sys.path.insert(0, str(BENCH_ROOT / sub))

import run_dacapo as dacapo  # noqa: E402
import run_jmh as jmh  # noqa: E402
import run_renaissance as renaissance  # noqa: E402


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

    def test_renaissance_parser_and_bmf(self) -> None:
        out = (
            "====== fj-kmeans (concurrency), iteration 0 completed (1200.5 ms) ======\n"
            "====== fj-kmeans (concurrency), iteration 1 completed (900.0 ms) ======\n"
            "====== fj-kmeans (concurrency), iteration 2 completed (800.0 ms) ======\n"
            "====== fj-kmeans (concurrency), iteration 3 completed (820.0 ms) ======\n"
        )
        parsed = renaissance.parse_renaissance_output(out)
        self.assertTrue(parsed["passed"])
        self.assertEqual(parsed["steady_median_ms"], 810.0)
        bmf = renaissance.to_bencher_bmf([{"workload": "fj-kmeans", "runtime": "ristretto-jit", "ok": True, "steady_median_ms": 810.0}])
        self.assertEqual(bmf["renaissance/fj-kmeans"]["latency"]["value"], 810.0)

    def test_jmh_comparison_and_bmf(self) -> None:
        r = [{"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 200.0, "scoreUnit": "ns/op"}}]
        o = [{"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "primaryMetric": {"score": 100.0, "scoreUnit": "ns/op"}}]
        rows = jmh.compare_jmh_results(r, o)
        self.assertEqual(rows[0]["pct_of_openjdk"], 50.0)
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


if __name__ == "__main__":
    unittest.main()
