"""Unit tests for the OpenJDK GC comparison aggregation and SVG graph generator."""
import json
from pathlib import Path
import tempfile
import unittest
import xml.etree.ElementTree as ET

from plot_openjdk_comparison import generate_all
from render_performance_md import build_markdown
from run_openjdk_comparison import extract_gc_stats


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
                    "service_max_us": {"median": 3741.5, "min": 3000.0, "max": 4000.0},
                    "response_p999_us": {"median": 2.0, "min": 1.0, "max": 3.0},
                    "response_p9999_us": {"median": 10.0, "min": 8.0, "max": 12.0},
                    "response_max_us": {"median": 3741.5, "min": 3000.0, "max": 4000.0},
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
                    "service_max_us": {"median": 4422.9, "min": 4000.0, "max": 4800.0},
                    "response_p999_us": {"median": p999, "min": p999 * 0.85, "max": p999 * 1.15},
                    "response_p9999_us": {"median": p999 * 4.0, "min": p999 * 3.5, "max": p999 * 4.5},
                    "response_max_us": {"median": 5686.0, "min": 5000.0, "max": 6000.0},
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
            "rustc": "rustc 1.100.1",
            "java": 'openjdk version "25.0.5"',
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

    def test_extract_gc_stats_does_not_fabricate_zero_stw_for_ristretto(self):
        rows = [
            {
                "status": "ok",
                "runtime": "ristretto-candidate-jit",
                "workload": "mixed",
                "rate": 0,
                "gc_observation": {"ristretto": {"collections_completed": 42}},
                "measurement": {"service": {"max_ns": 3_741_500}},
            },
            {
                "status": "ok",
                "runtime": "g1",
                "workload": "mixed",
                "rate": 0,
                "gc_observation": {
                    "gc_phase_pause_ms": {"count": 10, "max": 6.964, "total": 40.0}
                },
                "measurement": {"service": {"max_ns": 7_100_000}},
            },
        ]
        stats = extract_gc_stats(rows)
        rist = stats[("ristretto-candidate-jit", "mixed", 0)]
        self.assertEqual(rist["collections_median"], 42)
        self.assertIsNone(rist["gc_phase_pause_max_ms_median"])
        self.assertIsNone(rist["gc_phase_pause_total_ms_median"])
        self.assertAlmostEqual(rist["mutator_service_max_ms_median"], 3.7415)
        g1 = stats[("g1", "mixed", 0)]
        self.assertEqual(g1["collections_median"], 10)
        self.assertAlmostEqual(g1["gc_phase_pause_max_ms_median"], 6.964)

    def test_render_performance_md_reports_honest_stalls_and_wasip3(self):
        native = sample_results()
        wasi = sample_results()
        wasi["environment"]["mode"] = "wasi"
        wasi["environment"]["wasmtime"] = "wasmtime 48.0.11"
        wasi["runtimes"] = [
            "wasm-candidate",
            "ristretto-candidate",
            "serial-int",
            "parallel-int",
            "g1-int",
            "zgc-int",
            "shenandoah-int",
            "shenandoah-gen-int",
        ]
        # Remap groups to WASI runtime labels
        remapped = []
        mapping = {
            "ristretto-candidate-jit": ["wasm-candidate", "ristretto-candidate"],
            "serial": ["serial-int"],
            "parallel": ["parallel-int"],
            "g1": ["g1-int"],
            "zgc": ["zgc-int"],
            "shenandoah": ["shenandoah-int"],
            "shenandoah-gen": ["shenandoah-gen-int"],
        }
        for g in wasi["groups"]:
            for target_rt in mapping[g["runtime"]]:
                copy_g = dict(g)
                copy_g["runtime"] = target_rt
                remapped.append(copy_g)
        wasi["groups"] = remapped

        audit = {
            "schema_version": 3,
            "recorder": "ristretto-mutator-stall-v3",
            "global_stw_rendezvous_by_design": False,
            "covered_mutator_stall_sources": [
                "handshake_self_scan",
                "allocation_assist",
                "make_room_recovery",
            ],
            "environment": {
                "host": "Darwin-test",
                "cpu_model": "Apple M3 Max",
                "heap_mib": 64,
                "workers": 2,
                "warmup_seconds": 2,
                "measured_seconds": 5,
                "runtime": "ristretto-candidate-jit",
            },
            "workloads": [
                {
                    "workload": "allocation",
                    "measured_seconds": 5,
                    "collections_measured_min": 100,
                    "collections_total": 150,
                    "service_max_us": 278.0,
                    "dropped_events": 0,
                    "instrumented_capture_complete": True,
                    "stalls_by_kind": {
                        "handshake_self_scan": {"count": 200, "p99_ns": 1500, "max_ns": 4000},
                        "allocation_assist": {"count": 5, "p99_ns": 50000, "max_ns": 60000},
                        "make_room_recovery": {"count": 1, "p99_ns": 250000, "max_ns": 250000},
                    },
                }
            ],
        }
        md = build_markdown(native, wasi, audit)
        self.assertNotIn("wasm32-wasip2", md)
        self.assertIn("wasm32-wasip3", md)
        self.assertNotIn("/ **0 ms**", md)
        self.assertIn("3.74 ms", md)
        self.assertIn("handshake_self_scan", md)
        self.assertIn("allocation_assist", md)
        self.assertIn("make_room_recovery", md)
        self.assertIn("Methodology Caveats & Tradeoffs", md)
        self.assertIn("multi-thread", md)
        self.assertIn("fragmentation", md)


if __name__ == "__main__":
    unittest.main()
