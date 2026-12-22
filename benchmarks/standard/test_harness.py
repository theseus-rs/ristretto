#!/usr/bin/env python3
"""Unit tests for the AWFY + SciMark2 benchmark harness, SVG charts, and report renderer."""
from __future__ import annotations

import json
import math
from pathlib import Path
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import plot_openjdk_comparison as plotter  # noqa: E402
import render_performance_md as renderer  # noqa: E402
import run_openjdk_comparison as runner  # noqa: E402


def make_synthetic_records(mode: str = "native") -> tuple[list[dict], tuple[str, ...], str]:
    runtimes = runner.NATIVE_RUNTIMES if mode == "native" else runner.WASI_RUNTIMES
    baseline = "openjdk-c2" if mode == "native" else "openjdk-int"
    benches = [runner.BENCHMARK_BY_NAME["Mandelbrot"], runner.BENCHMARK_BY_NAME["DeltaBlue"], runner.BENCHMARK_BY_NAME["SciMark_LU"]]
    records = []
    for rep in range(3):
        for b in benches:
            for rt in runtimes:
                scale = {"ristretto-jit": 2.0, "openjdk-c2": 1.0, "openjdk-c1": 1.4,
                         "ristretto-wasi": 8.0, "ristretto-int": 5.0, "openjdk-int": 1.0}[rt]
                iters = []
                for i in range(6):
                    phase = "warmup" if i < 2 else "measured"
                    ns = int((5_000_000 if i == 0 else 2_000_000) * scale)
                    iters.append({
                        "benchmark": b.name,
                        "suite": b.suite,
                        "category": b.category,
                        "phase": phase,
                        "iteration": i,
                        "inner": 100,
                        "elapsed_ns": ns,
                        "mflops": (1000.0 / scale) if b.suite == "scimark2" else None,
                    })
                records.append({
                    "repeat": rep,
                    "benchmark": b.name,
                    "suite": b.suite,
                    "category": b.category,
                    "runtime": rt,
                    "inner": 100,
                    "status": "ok",
                    "peak_rss_bytes": int(80 * 1024 * 1024),
                    "iterations": iters,
                    "ristretto_gc": {"collections_completed": 3} if rt.startswith("ristretto") else None,
                })
    return records, runtimes, baseline


class HarnessTests(unittest.TestCase):
    def test_geomean(self) -> None:
        self.assertAlmostEqual(runner.geomean([25.0, 100.0]), 50.0, places=6)
        self.assertIsNone(runner.geomean([]))

    def test_aggregation_and_svg_native_and_wasi(self) -> None:
        benches = [runner.BENCHMARK_BY_NAME["Mandelbrot"], runner.BENCHMARK_BY_NAME["DeltaBlue"], runner.BENCHMARK_BY_NAME["SciMark_LU"]]
        for mode in ("native", "wasi"):
            records, runtimes, baseline = make_synthetic_records(mode)
            agg = runner.aggregate_records(records, baseline, runtimes, benches)
            consolidated = {
                "schema_version": 1,
                "mode": mode,
                "baseline_runtime": baseline,
                "runtimes": list(runtimes),
                "benchmarks": [
                    {"name": b.name, "suite": b.suite, "category": b.category, "inner": 100, "description": b.description}
                    for b in benches
                ],
                "environment": {
                    "cpu": "Test CPU",
                    "logical_cpus": 8,
                    "memory_gib": 32.0,
                    "os": "TestOS",
                    "platform": "TestOS-1.0",
                    "rustc": "rustc 1.100.1",
                    "java": 'openjdk version "25.0.5.1"',
                    "wasmtime": "wasmtime 51.0.0",
                    "heap_mib": 256,
                    "workers": 2,
                    "warmup_iters": 2,
                    "measured_iters": 4,
                    "repeats": 3,
                },
                "build_manifest": {
                    "awfy_commit": "deadbeef",
                    "awfy_sha256": "0" * 64,
                    "scimark2_sha256": "1" * 64,
                    "classes_sha256": "2" * 64,
                    "class_count": 104,
                },
                "integrity": {
                    "total_runs": len(records),
                    "passed_runs": len(records),
                    "failed_runs": 0,
                    "inputs_unchanged": True,
                    "schedule_complete": True,
                },
                "failures": [],
                "groups": agg["groups"],
                "summary_by_runtime": agg["summary_by_runtime"],
            }
            if mode == "native":
                self.assertAlmostEqual(
                    consolidated["summary_by_runtime"]["ristretto-jit"]["overall_geomean_pct"],
                    50.0,
                    places=2,
                )
            with tempfile.TemporaryDirectory() as td:
                out_dir = Path(td)
                prefix = "wasi_" if mode == "wasi" else ""
                manifest = plotter.render_all(consolidated, out_dir, prefix=prefix)
                self.assertGreaterEqual(len(manifest), 3)
                for fname in manifest:
                    svg_path = out_dir / fname
                    self.assertTrue(svg_path.is_file())
                    root = ET.fromstring(svg_path.read_bytes())
                    self.assertTrue(root.tag.endswith("svg"))
                md = renderer.build_markdown(consolidated, consolidated if mode == "wasi" else None, None)
                self.assertIn("Overall Geomean", md)
                self.assertIn("SciMark_LU", md)
                self.assertNotIn("## 4. Cold Startup & First-Iteration Latency", md)

                startup_sample = {
                    "os": "TestOS-arm64",
                    "repeats": 5,
                    "benchmarks": [
                        {"name": "HelloWorld", "description": "Minimal cold boot"},
                    ],
                    "groups": {
                        "HelloWorld": {
                            "openjdk-c2": {"median_ms": 23.07},
                            "ristretto-jit": {"median_ms": 29.97},
                            "ristretto-jit-cds": {"median_ms": 21.38},
                            "ristretto-wasi": {"median_ms": 208.17},
                            "ristretto-wasi-aot": {"median_ms": 122.89},
                        }
                    },
                }
                md_with_startup = renderer.build_markdown(
                    consolidated,
                    consolidated if mode == "wasi" else None,
                    None,
                    startup=startup_sample,
                )
                self.assertIn("## 4. Cold Startup & First-Iteration Latency", md_with_startup)
                self.assertIn("results/graphs/startup_comparison.svg", md_with_startup)
                self.assertIn("**21.38**", md_with_startup)
                self.assertIn("0.93×", md_with_startup)
                self.assertIn("**excluded** from the 19-benchmark steady-state compute geometric mean", md_with_startup)

    def test_benchmark_catalog_complete(self) -> None:
        self.assertEqual(len(runner.BENCHMARKS), 19)
        awfy_micro = [b for b in runner.BENCHMARKS if b.category == "awfy-micro"]
        awfy_macro = [b for b in runner.BENCHMARKS if b.category == "awfy-macro"]
        scimark = [b for b in runner.BENCHMARKS if b.category == "scimark2"]
        self.assertEqual(len(awfy_micro), 9)
        self.assertEqual(len(awfy_macro), 5)
        self.assertEqual(len(scimark), 5)

    def test_wasi_jit_command_builder(self) -> None:
        bench = runner.BENCHMARK_BY_NAME["Mandelbrot"]
        cmd = runner.build_command(
            "ristretto-wasi-jit",
            bench,
            bench.native_inner,
            5,
            5,
            Path("/jdk"),
            Path("/classes"),
            256,
            0,
            None,
            Path("/ristretto"),
            Path("/standard.wasm"),
            Path("/wasmtime"),
            Path("/linux-jdk"),
            Path("/wasm_jit_guest.wasm"),
            Path("node"),
            Path("/run-wasi-jit-guest.mjs"),
        )
        self.assertEqual(cmd[0], "node")
        self.assertIn("--wasm", cmd)
        self.assertIn("StandardBenchDriver", cmd)
        self.assertIn("Mandelbrot", cmd)
        self.assertIn("ristretto-wasi-jit", plotter.RUNTIME_META)


if __name__ == "__main__":
    unittest.main()
