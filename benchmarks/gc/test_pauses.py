"""Mutator stall telemetry contract tests; no fixtures here are qualification evidence."""
import copy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from acceptance import validate_pauses
from pauses import (
    COVERED_MUTATOR_STALL_SOURCES,
    RECORDER,
    ceiling_p99,
    observation,
    validate_trace,
    workload_digest,
)
from report import summarize
from test_qualification import packet, policy


def _build_summaries(events):
    by_kind = {}
    for kind in COVERED_MUTATOR_STALL_SOURCES:
        durs = sorted(
            e["end_ns"] - e["start_ns"]
            for e in events
            if e["kind"] == kind and e["end_ns"] is not None
        )
        opened = sum(1 for e in events if e["kind"] == kind and e["end_ns"] is None)
        by_kind[kind] = {
            "count": len(durs) + opened,
            "completed": len(durs),
            "retained": len(durs),
            "open": opened,
            "total_ns": sum(durs),
            "max_ns": durs[-1] if durs else None,
            "p99_ns": ceiling_p99(durs),
        }
    return by_kind


def fixture(events=None, *, clock="clock_monotonic_ns", resolution=1):
    if events is None:
        events = [
            {"sequence": 0, "kind": "handshake_self_scan", "start_ns": 100, "end_ns": 300},
            {"sequence": 1, "kind": "allocation_assist", "start_ns": 500, "end_ns": 1_500},
            {"sequence": 2, "kind": "make_room_recovery", "start_ns": 2_000, "end_ns": 12_000},
        ]
    identity = {
        "run_id": "unique-launch",
        "policy_sha256": "a" * 64,
        "source_archive_sha256": "b" * 64,
        "binary_sha256": "c" * 64,
        "workload_sha256": "d" * 64,
        "process_id": 123,
        "recorder_capacity": 8,
        "runtime": "ristretto-candidate",
        "workload": "allocation",
        "duration_ms": 1000,
        "warmup_ms": 1000,
        "rate": 0,
        "seed": 42,
    }
    return {
        "schema_version": 3,
        "diagnostic_only": True,
        "qualification": False,
        "identity": identity,
        "recorder": RECORDER,
        "scope": "instrumented_collector_lifetime",
        "clock": clock,
        "capture_start_ns": 1,
        "capture_end_ns": 10_000_000,
        "clock_resolution_ns": resolution,
        "capture_complete": False,
        "instrumented_capture_complete": True,
        "global_stw_rendezvous_by_design": False,
        "global_source_coverage_complete": False,
        "covered_mutator_stall_sources": list(COVERED_MUTATOR_STALL_SOURCES),
        "mutator_stall_model": "no global STW rendezvous by design; per-mutator stalls instrumented",
        "measurement_window": None,
        "measurement_boundaries": {"state": "missing", "errors": 0, "begin": None, "end": None},
        "gc_exposure": None,
        "total_stalls": len(events),
        "dropped_events": 0,
        "open_events": sum(1 for e in events if e["end_ns"] is None),
        "clock_errors": 0,
        "stalls_by_kind": _build_summaries(events),
        "measurement_stalls_by_kind": None,
        "events": events,
    }


def window(trace, start, end, counts=(10, 10, 12, 12)):
    trace["measurement_window"] = {"start_ns": start, "end_ns": end}
    trace["measurement_boundaries"] = {
        "state": "closed",
        "errors": 0,
        "begin": {
            "timestamp_ns": start,
            "observer_start_ns": start,
            "observer_end_ns": start,
            "collections_before": counts[0],
            "collections_after": counts[1],
        },
        "end": {
            "timestamp_ns": end,
            "observer_start_ns": end,
            "observer_end_ns": end,
            "collections_before": counts[2],
            "collections_after": counts[3],
        },
    }
    trace["gc_exposure"] = {
        "scope": "measurement",
        "collections_completed_lower_bound": counts[2] - counts[1],
        "collections_completed_upper_bound": counts[3] - counts[0],
    }
    overlapping = [
        e for e in trace["events"]
        if (e["end_ns"] is None and e["start_ns"] < end)
        or (e["end_ns"] is not None and e["start_ns"] < end and e["end_ns"] >= start)
    ]
    trace["measurement_stalls_by_kind"] = _build_summaries(overlapping)
    return trace


class PauseTraceTests(unittest.TestCase):
    def test_real_exec_preserves_recorded_process_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "identity.json"
            env = dict(os.environ, RISTRETTO_QUALIFICATION_RUN_ID="receipt-test")
            result = subprocess.run(
                [sys.executable, str(Path(__file__).with_name("process_identity.py")),
                 str(path), sys.executable, "-c", "import os; print(os.getpid())"],
                env=env, check=True, text=True, capture_output=True,
            )
            self.assertEqual(
                json.loads(path.read_text()),
                {"process_id": int(result.stdout), "run_id": "receipt-test"},
            )

    def test_class_manifest_binds_nested_classes_and_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "GcBench.class").write_bytes(b"main")
            (root / "nested").mkdir()
            (root / "nested/A.class").write_bytes(b"nested")
            raw = b"GcBench.class\0" + hashlib.sha256(b"main").hexdigest().encode() + b"\n"
            raw += b"nested/A.class\0" + hashlib.sha256(b"nested").hexdigest().encode() + b"\n"
            before = workload_digest(root)
            self.assertEqual(before, hashlib.sha256(raw).hexdigest())
            (root / "nested/A.class").write_bytes(b"changed")
            self.assertNotEqual(before, workload_digest(root))

    def test_empty_manifest_is_not_a_workload_binding(self):
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(ValueError):
            workload_digest(tmp)

    def test_mutator_stall_trace_records_per_kind_summaries_and_cross_platform_clock(self):
        trace = fixture(clock="process_instant_ns", resolution=None)
        result = validate_trace(trace, trace["identity"])
        self.assertFalse(result["qualification"])
        self.assertFalse(result["capture_complete"])
        self.assertFalse(result["source_coverage_complete"])
        self.assertFalse(result["global_stw_rendezvous_by_design"])
        self.assertEqual(result["covered_mutator_stall_sources"], COVERED_MUTATOR_STALL_SOURCES)
        self.assertIsNone(result["measurement"])
        self.assertIsNone(result["clock_resolves_budget"])
        self.assertEqual(result["max_observed_continuous_stall_ns"], 10_000)
        self.assertEqual(result["stalls_by_kind"]["handshake_self_scan"]["max_ns"], 200)
        self.assertEqual(result["stalls_by_kind"]["allocation_assist"]["max_ns"], 1_000)
        self.assertEqual(result["stalls_by_kind"]["make_room_recovery"]["max_ns"], 10_000)

    def test_zero_duration_tick_event_is_accepted_on_coarse_clocks(self):
        trace = fixture(
            events=[{"sequence": 0, "kind": "handshake_self_scan", "start_ns": 100, "end_ns": 100}],
            clock="process_instant_ns",
            resolution=None,
        )
        result = validate_trace(trace, trace["identity"])
        self.assertEqual(result["max_observed_continuous_stall_ns"], 0)
        self.assertEqual(result["stalls_by_kind"]["handshake_self_scan"]["p99_ns"], 0)

    def test_identity_substitution_is_rejected(self):
        original = fixture()
        for key in original["identity"]:
            with self.subTest(field=key), self.assertRaisesRegex(ValueError, "identity"):
                trace = copy.deepcopy(original)
                trace["identity"][key] = "different"
                validate_trace(trace, original["identity"])

    def test_no_events_remains_non_qualifying(self):
        trace = fixture(events=[])
        result = validate_trace(trace, trace["identity"])
        self.assertIsNone(result["max_observed_continuous_stall_ns"])
        self.assertFalse(result["capture_complete"])
        with self.assertRaises(ValueError):
            validate_pauses(trace, policy()["coordination_audit"], (1, 10_000_000))

    def test_explicit_missing_and_duplicate_stream(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / "stdout.txt").write_text("no telemetry\n")
            self.assertIsNone(observation(path))
            text = "RISTRETTO_PAUSES " + json.dumps(fixture()) + "\n"
            (path / "stdout.txt").write_text(text * 2)
            with self.assertRaises(ValueError):
                observation(path)

    def test_overflow_and_open_events_retained_as_incomplete(self):
        events = [{"sequence": 0, "kind": "allocation_assist", "start_ns": 100, "end_ns": 300}]
        trace = fixture(events=events)
        trace["identity"]["recorder_capacity"] = 1
        trace.update(total_stalls=2, dropped_events=1, instrumented_capture_complete=False)
        trace["stalls_by_kind"]["make_room_recovery"].update(
            count=1, completed=1, retained=0, open=0, total_ns=500, max_ns=500, p99_ns=None
        )
        self.assertEqual(validate_trace(trace, trace["identity"])["dropped_events"], 1)

        trace["events"][0]["end_ns"] = None
        trace["open_events"] = 1
        trace["stalls_by_kind"]["allocation_assist"].update(
            count=1, completed=0, retained=0, open=1, total_ns=0, max_ns=None, p99_ns=None
        )
        self.assertEqual(validate_trace(trace, trace["identity"])["open_events"], 1)

        trace["instrumented_capture_complete"] = True
        with self.assertRaises(ValueError):
            validate_trace(trace, trace["identity"])

    def test_stall_budget_threshold_is_exclusive(self):
        for duration, violated in [(999_999, False), (1_000_000, True), (1_000_001, True)]:
            trace = fixture(
                events=[{"sequence": 0, "kind": "make_room_recovery", "start_ns": 100, "end_ns": 100 + duration}]
            )
            self.assertEqual(validate_trace(trace, trace["identity"])["observed_budget_violation"], violated)

    def test_measurement_boundary_crossing_preserves_full_duration(self):
        trace = fixture(
            events=[{"sequence": 0, "kind": "make_room_recovery", "start_ns": 100, "end_ns": 2_000_100}]
        )
        window(trace, 1_999_999, 2_000_000)
        observed = validate_trace(trace, trace["identity"])
        self.assertTrue(observed["observed_budget_violation"])
        self.assertEqual(observed["measurement"]["boundary_crossings"], 1)
        self.assertEqual(observed["measurement"]["max_full_event_ns"], 2_000_000)
        self.assertEqual(
            observed["measurement"]["stalls_by_kind"]["make_room_recovery"]["max_ns"],
            2_000_000,
        )

    def test_measured_gc_excludes_warmup_and_bounds_boundary_races(self):
        trace = window(fixture(), 500, 1000, (10, 11, 12, 13))
        checked = validate_trace(trace, trace["identity"], 500)
        self.assertEqual(checked["measurement"]["gc_exposure"], {
            "scope": "measurement",
            "collections_completed_lower_bound": 1,
            "collections_completed_upper_bound": 3,
        })
        with self.assertRaisesRegex(ValueError, "Java duration"):
            validate_trace(trace, trace["identity"], 499)
        trace["gc_exposure"]["collections_completed_lower_bound"] = 12
        with self.assertRaisesRegex(ValueError, "GC"):
            validate_trace(trace, trace["identity"], 500)

    def test_missing_duplicate_and_out_of_order_boundaries_fail_measured_binding(self):
        trace = fixture()
        with self.assertRaisesRegex(ValueError, "boundaries missing"):
            validate_trace(trace, trace["identity"], 500)
        for change in [
            lambda t: t["measurement_boundaries"].update(errors=1),
            lambda t: t["measurement_boundaries"].update(state="open"),
            lambda t: t["measurement_boundaries"]["end"].update(observer_start_ns=1),
        ]:
            changed = window(fixture(), 500, 1000)
            change(changed)
            with self.assertRaises(ValueError):
                validate_trace(changed, changed["identity"], 500)

    def test_corrupt_counters_order_scope_and_false_complete_claims(self):
        for field, value in [
            ("total_stalls", 0),
            ("open_events", 1),
            ("scope", "whole_process"),
            ("capture_complete", True),
            ("global_source_coverage_complete", True),
            ("global_stw_rendezvous_by_design", True),
            ("covered_mutator_stall_sources", ["handshake_self_scan"]),
            ("capture_end_ns", 200),
        ]:
            trace = fixture()
            trace[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                validate_trace(trace, trace["identity"])

    def test_diagnostic_markers_cannot_be_relabelled_into_pause_acceptance(self):
        valid = packet("id", "a" * 64, [], 1, 10**9)["pauses"]
        for change in [{"diagnostic_only": True}, {"qualification": False}]:
            with self.assertRaises(ValueError):
                validate_pauses(dict(valid, **change), policy()["coordination_audit"], (0, 3 * 10**9))

    def test_diagnostic_rows_do_not_enter_timing_groups(self):
        row = {
            "status": "ok",
            "runtime": "ristretto-candidate",
            "workload": "allocation",
            "rate": 0,
            "directory": "diagnostic",
            "pause_evidence": fixture(),
        }
        summary = summarize([row])
        self.assertEqual(summary["groups"], [])
        self.assertEqual(len(summary["diagnostics"]), 1)


if __name__ == "__main__":
    unittest.main()
