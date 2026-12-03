"""Unit tests for the OpenJDK GC comparison aggregation and SVG graph generator."""
import json
from pathlib import Path
import tempfile
import unittest
import xml.etree.ElementTree as ET

from plot_openjdk_comparison import generate_all


def sample_results():
    runtimes = [
        "ristretto-candidate-jit",
        "serial",
        "parallel",
        "g1",
        "zgc",
        "shenandoah",
        "shenandoah-gen",
    ]
    workloads = ["control", "allocation", "roots", "mixed", "reference-array"]
    scheduled_rates = {
        "control": 10_000_000,
        "allocation": 10_000_000,
        "roots": 5_000_000,
        "mixed": 5_000_000,
        "reference-array": 350_000,
    }
    groups = []
    for idx_w, wl in enumerate(workloads):
        for idx_r, rt in enumerate(runtimes):
            tp = 20_000_000 / (idx_w + 1) * (1.0 + 0.05 * idx_r)
            p999 = 15.0 * (idx_r + 1) * (idx_w + 1)
            groups.append({
                "runtime": rt,
                "workload": wl,
                "rate": 0,
                "regime": "saturation",
                "target": "native",
                "runs": 3,
                "runs_with_process_gc": 3 if wl != "control" else 0,
                "tail_samples_sufficient": True,
                "metrics": {
                    "throughput_ops_s": {"median": tp, "min": tp * 0.95, "max": tp * 1.05},
                    "service_p999_us": {"median": 2.0, "min": 1.0, "max": 3.0},
                    "response_p999_us": {"median": 2.0, "min": 1.0, "max": 3.0},
                    "response_p9999_us": {"median": 10.0, "min": 8.0, "max": 12.0},
                    "process_peak_rss_mib": {"median": 90.0 + 10.0 * idx_r, "min": 88.0 + 10.0 * idx_r, "max": 92.0 + 10.0 * idx_r},
                    "unfinished": {"median": 0, "min": 0, "max": 0},
                },
                "gc_stats": {"collections_median": 50},
            })
            groups.append({
                "runtime": rt,
                "workload": wl,
                "rate": scheduled_rates[wl],
                "regime": "scheduled",
                "target": "native",
                "runs": 3,
                "runs_with_process_gc": 3 if wl != "control" else 0,
                "tail_samples_sufficient": True,
                "metrics": {
                    "throughput_ops_s": {"median": scheduled_rates[wl], "min": scheduled_rates[wl] * 0.99, "max": scheduled_rates[wl]},
                    "service_p999_us": {"median": p999 * 0.5, "min": p999 * 0.4, "max": p999 * 0.6},
                    "response_p999_us": {"median": p999, "min": p999 * 0.85, "max": p999 * 1.15},
                    "response_p9999_us": {"median": p999 * 4.0, "min": p999 * 3.5, "max": p999 * 4.5},
                    "process_peak_rss_mib": {"median": 90.0 + 10.0 * idx_r, "min": 88.0 + 10.0 * idx_r, "max": 92.0 + 10.0 * idx_r},
                    "unfinished": {"median": 0, "min": 0, "max": 0},
                },
                "gc_stats": {"collections_median": 25},
            })
    return {
        "schema": 1,
        "generated_utc": "2026-11-30T00:00:00Z",
        "environment": {
            "host": "Linux-test",
            "cpu_model": "Test CPU",
            "logical_cpus": 32,
            "memory_gib": 64.0,
            "cpus": [0, 2],
            "workers": 2,
            "heap_mib": 64,
            "seconds": 5,
            "warmup": 3,
            "repeats": 3,
            "seed": 42,
        },
        "runtimes": runtimes,
        "workloads": workloads,
        "scheduled_rates": scheduled_rates,
        "integrity_inputs_unchanged": True,
        "schedule_complete": True,
        "failures": [],
        "groups": groups,
    }


class OpenJdkComparisonPlotTests(unittest.TestCase):
    def test_generates_five_valid_svg_graphs_and_manifest(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            results_path = root / "results.json"
            results_path.write_text(json.dumps(sample_results()))
            out_dir = root / "graphs"
            names = generate_all(results_path, out_dir)
            expected = {
                "throughput_saturation.svg",
                "latency_p999_scheduled.svg",
                "latency_p9999_scheduled.svg",
                "memory_peak_rss.svg",
                "throughput_vs_latency_tradeoff.svg",
            }
            self.assertEqual(set(names), expected)
            for name in expected:
                svg_path = out_dir / name
                self.assertTrue(svg_path.is_file())
                tree = ET.fromstring(svg_path.read_text(encoding="utf-8"))
                self.assertTrue(tree.tag.endswith("svg"))
            manifest = json.loads((out_dir / "graphs-manifest.json").read_text())
            self.assertEqual(set(manifest["graphs_sha256"].keys()), expected)


if __name__ == "__main__":
    unittest.main()
