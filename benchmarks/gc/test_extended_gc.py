#!/usr/bin/env python3
"""Unit tests for the extended GC benchmark harness and HyperAlloc runner."""
from __future__ import annotations

from pathlib import Path
import sys
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import run_extended_gc as ext  # noqa: E402
import run_hyperalloc as ha  # noqa: E402


class ExtendedGcTests(unittest.TestCase):
    def test_schedule_expands_scaling_matrix_and_regimes(self) -> None:
        sched = ext.expand_schedule(
            list(ext.WORKLOADS),
            heap_mib=512,
            occupancy_pct=65,
            mutators_list=[1, 4],
            workers_list=[1, 2],
            seconds=5,
        )
        # 2 high-occupancy + 4 scaling-matrix + 2 dense + 2 references + 2 rss-uncommit = 12
        self.assertEqual(len(sched), 12)
        labels = [item[0] for item in sched]
        self.assertIn("scaling-matrix/m4_w2", labels)
        self.assertIn("high-occupancy/heap512m/occ65/w2", labels)
        self.assertIn("rss-uncommit/burst256m/w1", labels)

    def test_parse_extended_stdout(self) -> None:
        raw = 'warmup...\nGC_EXT_RESULT {"schema":1,"workload":"references","ops":12345,"p99_us":18}\n'
        parsed = ext.parse_extended_stdout(raw)
        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertEqual(parsed["workload"], "references")
        self.assertEqual(parsed["ops"], 12345)

    def test_build_command_ristretto_and_openjdk(self) -> None:
        r_cmd = ext.build_command(
            "ristretto", Path("/jdk"), Path("/bin/java"), Path("/classes"), 512, 4, ["references", "5"]
        )
        self.assertIn("-Xmx512m", r_cmd)
        self.assertIn("-XX:ParallelGCThreads=4", r_cmd)
        self.assertIn("GcExtendedBench", r_cmd)

        o_cmd = ext.build_command(
            "openjdk-zgc", Path("/jdk"), None, Path("/classes"), 1024, 2, ["high-occupancy", "1024", "60", "5"]
        )
        self.assertIn("-XX:+UseZGC", o_cmd)
        self.assertIn("-Xmx1024m", o_cmd)
        self.assertEqual(
            ext.filter_runtimes_for_java(["ristretto", "openjdk-g1", "openjdk-shenandoah", "openjdk-zgc"], "8"),
            ["ristretto", "openjdk-g1"],
        )
        self.assertEqual(
            ext.filter_runtimes_for_java(["ristretto", "openjdk-g1", "openjdk-shenandoah", "openjdk-zgc"], "11"),
            ["ristretto", "openjdk-g1", "openjdk-shenandoah"],
        )
        self.assertEqual(
            ext.filter_runtimes_for_java(["ristretto", "openjdk-g1", "openjdk-shenandoah", "openjdk-zgc"], "21"),
            ["ristretto", "openjdk-g1", "openjdk-shenandoah", "openjdk-zgc"],
        )

    def test_hyperalloc_args_and_output_parser(self) -> None:
        flags = ha.build_hyperalloc_args(
            alloc_rate_mb_s=256,
            duration_sec=30,
            heap_mb=1024,
            long_lived_mb=512,
            min_obj_bytes=64,
            max_obj_bytes=4096,
            threads=4,
            log_file=Path("/tmp/ha.csv"),
        )
        self.assertIn("-a=256", flags)
        self.assertIn("-l=512", flags)
        self.assertIn("-t=4", flags)

        sample_out = (
            "Allocation rate: 255.4 MB/s\n"
            "p50: 120 us\n"
            "p99: 1.45 ms\n"
            "p99.9: 4.80 ms\n"
            "Max: 12.2 ms\n"
        )
        metrics = ha.parse_hyperalloc_output(sample_out)
        self.assertAlmostEqual(metrics["allocation_rate_mb_s"], 255.4, places=1)
        lat = metrics["latencies_ms"]
        self.assertAlmostEqual(lat["p50"], 0.12, places=3)
        self.assertAlmostEqual(lat["p99"], 1.45, places=3)
        self.assertAlmostEqual(lat["max"], 12.2, places=3)


if __name__ == "__main__":
    unittest.main()
