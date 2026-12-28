#!/usr/bin/env python3
"""Unit tests for Bencher BMF exporter and performance gate checks."""
from __future__ import annotations

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_bmf as exporter  # noqa: E402


class ExportBmfTests(unittest.TestCase):
    def test_standard_conversion_and_gates(self) -> None:
        sample = {
            "mode": "native",
            "groups": [
                {"benchmark": "Mandelbrot", "runtime": "ristretto-jit", "steady_median_us": 33940.0, "normalized_pct": 67.1},
                {"benchmark": "Havlak", "runtime": "ristretto-jit", "steady_median_us": 53500.0, "normalized_pct": 35.9},
            ],
            "summary_by_runtime": {"ristretto-jit": {"overall_geomean_pct": 64.9}},
        }
        bmf, _ = exporter.convert_standard(sample)
        self.assertEqual(bmf["standard/native/Mandelbrot"]["latency"]["value"], 33940.0)
        self.assertEqual(bmf["standard/native/overall_geomean_pct_of_baseline"]["throughput"]["value"], 64.9)

        self.assertEqual(exporter.check_standard_gates(sample, min_geomean_pct=50.0, min_floor_pct=35.0), [])
        self.assertEqual(len(exporter.check_standard_gates(sample, min_geomean_pct=70.0, min_floor_pct=40.0)), 2)

    def test_startup_compiler_and_gc_conversions(self) -> None:
        startup_bmf = exporter.convert_startup({
            "groups": {"HelloWorld": {"ristretto-jit-cds": {"median_ms": 89.4}, "openjdk-c2": {"median_ms": 29.9}}}
        })
        self.assertIn("startup/ristretto-jit-cds/HelloWorld", startup_bmf)
        self.assertNotIn("startup/openjdk-c2/HelloWorld", startup_bmf)

        compiler_bmf = exporter.convert_compiler({"hello_world": {"ristretto": {"median_ms": 14.2}}})
        self.assertEqual(compiler_bmf["compiler/hello_world"]["latency"]["value"], 14.2)

        gc_bmf = exporter.convert_gc({
            "groups": [
                {"runtime": "ristretto-candidate-jit", "workload": "allocation", "rate": 0, "throughput_ops_s": 21_000_000},
                {"runtime": "ristretto-candidate-jit", "workload": "allocation", "rate": 10_000_000, "response_p999_us": 24.0},
            ]
        })
        self.assertEqual(gc_bmf["gc/ristretto-candidate-jit/allocation/saturation"]["throughput"]["value"], 21_000_000.0)
        self.assertEqual(gc_bmf["gc/ristretto-candidate-jit/allocation/scheduled_p999_us"]["latency"]["value"], 24.0)

    def test_dacapo_renaissance_and_jmh_conversions(self) -> None:
        dac_bmf = exporter.convert_app_suite(
            {
                "groups": [
                    {"workload": "lusearch", "runtime": "ristretto-jit", "steady_median_ms": 410.0},
                    {"workload": "lusearch", "runtime": "openjdk-c2", "steady_median_ms": 205.0},
                ],
                "summary_by_runtime": {"ristretto-jit": {"suite_geomean_pct": 50.0}},
            },
            "dacapo",
        )
        self.assertEqual(dac_bmf["dacapo/lusearch"]["latency"]["value"], 410.0)
        self.assertEqual(dac_bmf["dacapo/suite_geomean_pct_of_baseline"]["throughput"]["value"], 50.0)

        ren_bmf = exporter.convert_app_suite(
            {
                "groups": [
                    {"workload": "fj-kmeans", "runtime": "ristretto-jit", "steady_median_ms": 800.0},
                ],
                "summary_by_runtime": {"ristretto-jit": {"suite_geomean_pct": 62.5}},
            },
            "renaissance",
        )
        self.assertEqual(ren_bmf["renaissance/fj-kmeans"]["latency"]["value"], 800.0)
        self.assertEqual(ren_bmf["renaissance/suite_geomean_pct_of_baseline"]["throughput"]["value"], 62.5)

        jmh_bmf = exporter.convert_jmh(
            {
                "results": [
                    {"benchmark": "dev.ristretto.bench.VectorApiBench.vectorApiDotProduct", "ristretto_score": 180.0},
                ],
                "category_summary": {"vector-api": {"geomean_pct": 55.5}},
            }
        )
        self.assertEqual(jmh_bmf["jmh/VectorApiBench.vectorApiDotProduct"]["latency"]["value"], 180.0)
        self.assertEqual(jmh_bmf["jmh/vector-api/geomean_pct_of_openjdk"]["throughput"]["value"], 55.5)


if __name__ == "__main__":
    unittest.main()
