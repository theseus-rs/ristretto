"""Validate cross-platform per-mutator GC stall captures without qualifying them.

Ristretto's Generational Immix collector has no global STW rendezvous by design.
This recorder instruments the three concrete per-mutator stall sources
(`handshake_self_scan`, `allocation_assist`, `make_room_recovery`) rather than
pretending zero global stops equals zero mutator latency. Raw failing or
overflowed traces remain reviewable.
"""
import hashlib
import json
from pathlib import Path

from acceptance import PAUSE_LIMIT_NS, fields, integer, sha256

RECORDER = "ristretto-mutator-stall-v3"
COVERED_MUTATOR_STALL_SOURCES = [
    "handshake_self_scan",
    "allocation_assist",
    "make_room_recovery",
]
VALID_CLOCKS = {"clock_monotonic_ns", "process_instant_ns"}


def workload_digest(root):
    """Sorted UTF-8 relative path + NUL + lowercase class SHA-256 + LF."""
    root = Path(root)
    paths = sorted(root.rglob("*.class"))
    if not paths:
        raise ValueError("workload class manifest is empty")
    digest = hashlib.sha256()
    for path in paths:
        digest.update(path.relative_to(root).as_posix().encode("utf-8"))
        digest.update(b"\0")
        digest.update(hashlib.sha256(path.read_bytes()).hexdigest().encode("ascii"))
        digest.update(b"\n")
    return digest.hexdigest()


def observation(directory):
    lines = [line[len("RISTRETTO_PAUSES "):]
             for line in (Path(directory) / "stdout.txt").read_text().splitlines()
             if line.startswith("RISTRETTO_PAUSES ")]
    if not lines:
        return None
    if len(lines) != 1:
        raise ValueError("expected exactly one RISTRETTO_PAUSES packet")
    return json.loads(lines[0])


def ceiling_p99(sorted_durations):
    if not sorted_durations:
        return None
    rank = (len(sorted_durations) * 99 + 99) // 100
    return sorted_durations[min(max(rank - 1, 0), len(sorted_durations) - 1)]


def _validate_kind_summary_map(summary_map, durations_by_kind, open_by_kind, dropped, label):
    fields(summary_map, " ".join(COVERED_MUTATOR_STALL_SOURCES), label)
    total_count = 0
    for kind in COVERED_MUTATOR_STALL_SOURCES:
        entry = summary_map[kind]
        fields(entry, "count completed retained open total_ns max_ns p99_ns", f"{label}.{kind}")
        count = integer(entry["count"], f"{label}.{kind}.count")
        completed = integer(entry["completed"], f"{label}.{kind}.completed")
        retained = integer(entry["retained"], f"{label}.{kind}.retained")
        opened = integer(entry["open"], f"{label}.{kind}.open")
        total_ns = integer(entry["total_ns"], f"{label}.{kind}.total_ns")
        max_ns = entry["max_ns"]
        p99_ns = entry["p99_ns"]
        if max_ns is not None:
            integer(max_ns, f"{label}.{kind}.max_ns")
        if p99_ns is not None:
            integer(p99_ns, f"{label}.{kind}.p99_ns")

        durs = sorted(durations_by_kind[kind])
        if retained != len(durs) or opened != open_by_kind[kind]:
            raise ValueError(f"{label}.{kind} retained/open counts differ from event stream")
        if p99_ns != ceiling_p99(durs):
            raise ValueError(f"{label}.{kind} p99_ns differs from retained event stream")
        if completed < retained or count < completed + opened:
            raise ValueError(f"{label}.{kind} totals inconsistent with retained events")
        if completed == 0 and (max_ns is not None or total_ns != 0):
            raise ValueError(f"{label}.{kind} reported duration with zero completed events")
        if completed > 0 and max_ns is None:
            raise ValueError(f"{label}.{kind} missing max_ns for completed events")
        if durs and (max_ns is None or max_ns < durs[-1] or total_ns < sum(durs)):
            raise ValueError(f"{label}.{kind} summary below retained event stream")
        if dropped == 0:
            if count != retained + opened or completed != retained:
                raise ValueError(f"{label}.{kind} counts differ from complete event stream")
            expected_max = durs[-1] if durs else None
            if max_ns != expected_max or total_ns != sum(durs):
                raise ValueError(f"{label}.{kind} durations differ from complete event stream")
        total_count += count
    return total_count


def validate_trace(trace, expected_identity, measurement_elapsed_ns=None):
    if measurement_elapsed_ns is not None:
        integer(measurement_elapsed_ns, "measured Java duration", 1)
    if not isinstance(trace, dict):
        raise ValueError("mutator stall trace missing")
    if (type(trace.get("schema_version")) is not int or trace["schema_version"] != 3
            or trace.get("diagnostic_only") is not True or trace.get("qualification") is not False
            or trace.get("recorder") != RECORDER
            or trace.get("scope") != "instrumented_collector_lifetime"
            or trace.get("clock") not in VALID_CLOCKS):
        raise ValueError("unsupported mutator stall recorder")
    identity = trace.get("identity")
    fields(identity, "run_id policy_sha256 source_archive_sha256 binary_sha256 workload_sha256 "
           "process_id recorder_capacity runtime workload duration_ms warmup_ms rate seed", "pause identity")
    if identity != expected_identity:
        raise ValueError("pause trace differs from launched process/workload/build identity")
    if not isinstance(identity["run_id"], str) or not identity["run_id"]:
        raise ValueError("pause run identity missing")
    integer(identity["process_id"], "pause process id", 1)
    capacity = integer(identity["recorder_capacity"], "pause recorder capacity", 1)
    sha256(identity["workload_sha256"], "workload_sha256")
    if identity["source_archive_sha256"] is not None:
        sha256(identity["source_archive_sha256"], "source_archive_sha256")
    if identity["binary_sha256"] is not None:
        sha256(identity["binary_sha256"], "binary_sha256")
    elif not str(identity["runtime"]).startswith("wasm-"):
        raise ValueError("binary_sha256 required for native pause traces")
    if identity["policy_sha256"] is not None:
        sha256(identity["policy_sha256"], "pause policy")
    if (trace.get("global_stw_rendezvous_by_design") is not False
            or trace.get("global_source_coverage_complete") is not False
            or trace.get("covered_mutator_stall_sources") != COVERED_MUTATOR_STALL_SOURCES):
        raise ValueError("mutator stall recorder coverage declaration mismatch")
    if not isinstance(trace.get("mutator_stall_model"), str) or not trace["mutator_stall_model"].strip():
        raise ValueError("mutator stall model description missing")
    start = integer(trace.get("capture_start_ns"), "pause capture start")
    end = integer(trace.get("capture_end_ns"), "pause capture end", start)
    resolution = trace.get("clock_resolution_ns")
    if resolution is not None:
        resolution = integer(resolution, "pause clock resolution", 1)
    dropped = integer(trace.get("dropped_events"), "dropped pause events")
    opened = integer(trace.get("open_events"), "open pause events")
    errors = integer(trace.get("clock_errors"), "pause clock errors")
    total_stalls = integer(trace.get("total_stalls"), "total mutator stalls")
    if trace.get("capture_complete") is not False:
        raise ValueError("diagnostic mutator stall telemetry cannot claim complete global capture")
    complete = trace.get("instrumented_capture_complete")
    if type(complete) is not bool or (complete and (dropped or opened or errors)):
        raise ValueError("pause recorder claimed complete capture after evidence loss")
    events = trace.get("events")
    if not isinstance(events, list):
        raise ValueError("pause event stream missing")
    if total_stalls != len(events) + dropped or len(events) != min(total_stalls, capacity):
        raise ValueError("total stalls differ from retained and dropped event counts")

    intervals = []
    durations_by_kind = {kind: [] for kind in COVERED_MUTATOR_STALL_SOURCES}
    open_by_kind = {kind: 0 for kind in COVERED_MUTATOR_STALL_SOURCES}
    retained_events = []
    unfinished = 0
    for sequence, event in enumerate(events):
        fields(event, "sequence kind start_ns end_ns", "pause event")
        kind = event["kind"]
        if integer(event["sequence"], "pause sequence") != sequence or kind not in durations_by_kind:
            raise ValueError("pause sequence/kind mismatch")
        ev_start = integer(event["start_ns"], "stall start")
        if not start <= ev_start <= end:
            raise ValueError("stall start outside capture")
        ev_end = event["end_ns"]
        if ev_end is None:
            unfinished += 1
            open_by_kind[kind] += 1
            retained_events.append((kind, ev_start, None))
            continue
        ev_end = integer(ev_end, "stall end", ev_start)
        if ev_end > end:
            raise ValueError("stall end outside capture")
        durations_by_kind[kind].append(ev_end - ev_start)
        intervals.append((ev_start, ev_end))
        retained_events.append((kind, ev_start, ev_end))
    if opened != unfinished:
        raise ValueError("unfinished pause count differs from event stream")

    stalls_by_kind = trace.get("stalls_by_kind")
    counted_total = _validate_kind_summary_map(
        stalls_by_kind, durations_by_kind, open_by_kind, dropped, "stalls_by_kind"
    )
    if counted_total != total_stalls:
        raise ValueError("per-kind stall totals differ from total_stalls")

    merged = []
    for begin_ns, finish_ns in sorted(intervals):
        if merged and begin_ns <= merged[-1][1]:
            merged[-1][1] = max(finish_ns, merged[-1][1])
        else:
            merged.append([begin_ns, finish_ns])
    maximum = max((finish_ns - begin_ns for begin_ns, finish_ns in merged), default=None)

    measurement = trace.get("measurement_window")
    boundaries = trace.get("measurement_boundaries")
    fields(boundaries, "state errors begin end", "measurement boundaries")
    boundary_errors = integer(boundaries["errors"], "measurement protocol errors")
    if boundaries["state"] not in {"missing", "begin_incomplete", "open", "end_incomplete", "closed"}:
        raise ValueError("invalid measurement protocol state")

    def boundary(value):
        fields(value, "timestamp_ns observer_start_ns observer_end_ns collections_before collections_after",
               "measurement boundary")
        first = integer(value["observer_start_ns"], "observer start", start)
        timestamp = integer(value["timestamp_ns"], "boundary timestamp", first)
        last = integer(value["observer_end_ns"], "observer end", timestamp)
        before = integer(value["collections_before"], "GC count before boundary")
        after = integer(value["collections_after"], "GC count after boundary", before)
        if last > end:
            raise ValueError("measurement observer outside capture")
        return value

    begin_boundary = boundary(boundaries["begin"]) if boundaries["begin"] is not None else None
    end_boundary = boundary(boundaries["end"]) if boundaries["end"] is not None else None
    expected_presence = {"missing": (False, False), "begin_incomplete": (False, False),
                         "open": (True, False), "end_incomplete": (True, False), "closed": (True, True)}
    if (begin_boundary is not None, end_boundary is not None) != expected_presence[boundaries["state"]]:
        raise ValueError("measurement state does not match boundaries")

    meas_by_kind_raw = trace.get("measurement_stalls_by_kind")
    if measurement is None:
        if boundaries["state"] == "closed" or trace.get("gc_exposure") is not None or meas_by_kind_raw is not None:
            raise ValueError("measurement window missing for closed boundaries")
        if measurement_elapsed_ns is not None:
            raise ValueError("real measured-window boundaries missing")
    else:
        if boundary_errors or boundaries["state"] != "closed" or errors:
            raise ValueError("measurement boundary protocol or clock incomplete")
        fields(measurement, "start_ns end_ns", "pause measurement window")
        begin_ns = integer(measurement["start_ns"], "measurement start", start)
        finish_ns = integer(measurement["end_ns"], "measurement end", begin_ns + 1)
        if (finish_ns > end or begin_ns != begin_boundary["timestamp_ns"]
                or finish_ns != end_boundary["timestamp_ns"]
                or end_boundary["observer_start_ns"] < begin_boundary["observer_end_ns"]):
            raise ValueError("pause measurement does not match monotonic boundaries")
        if measurement_elapsed_ns is not None and finish_ns - begin_ns != measurement_elapsed_ns:
            raise ValueError("pause/GC window differs from measured Java duration")
        gc = trace.get("gc_exposure")
        fields(gc, "scope collections_completed_lower_bound collections_completed_upper_bound", "GC exposure")
        lower = integer(gc["collections_completed_lower_bound"], "GC lower bound")
        upper = integer(gc["collections_completed_upper_bound"], "GC upper bound", lower)
        if (gc["scope"] != "measurement"
                or lower != end_boundary["collections_before"] - begin_boundary["collections_after"]
                or upper != end_boundary["collections_after"] - begin_boundary["collections_before"]):
            raise ValueError("GC exposure differs from boundary counter samples")

        win_durations = {kind: [] for kind in COVERED_MUTATOR_STALL_SOURCES}
        win_open = {kind: 0 for kind in COVERED_MUTATOR_STALL_SOURCES}
        touching = []
        for kind, ev_start, ev_end in retained_events:
            if ev_end is None:
                if ev_start < finish_ns:
                    win_open[kind] += 1
            elif ev_start < finish_ns and ev_end >= begin_ns:
                win_durations[kind].append(ev_end - ev_start)
                touching.append((ev_start, ev_end))
        if meas_by_kind_raw is not None:
            _validate_kind_summary_map(
                meas_by_kind_raw, win_durations, win_open, 0, "measurement_stalls_by_kind"
            )
        measurement = {
            "elapsed_ns": finish_ns - begin_ns,
            "overlapping_events": len(touching),
            "boundary_crossings": sum(a < begin_ns or b > finish_ns for a, b in touching),
            "max_full_event_ns": max((b - a for a, b in touching), default=None),
            "begin_observer_ns": begin_boundary["observer_end_ns"] - begin_boundary["observer_start_ns"],
            "end_observer_ns": end_boundary["observer_end_ns"] - end_boundary["observer_start_ns"],
            "gc_exposure": gc,
            "stalls_by_kind": meas_by_kind_raw,
            "qualification": False,
        }
    return {
        "diagnostic_only": True,
        "qualification": False,
        "capture_complete": False,
        "instrumented_capture_complete": complete,
        "source_coverage_complete": False,
        "global_stw_rendezvous_by_design": False,
        "covered_mutator_stall_sources": list(COVERED_MUTATOR_STALL_SOURCES),
        "event_count": len(events),
        "total_stalls": total_stalls,
        "open_events": opened,
        "dropped_events": dropped,
        "clock_errors": errors,
        "stalls_by_kind": stalls_by_kind,
        "max_observed_continuous_stall_ns": maximum,
        "observed_budget_violation": maximum is not None and maximum >= PAUSE_LIMIT_NS,
        "clock_resolves_budget": resolution < PAUSE_LIMIT_NS if resolution is not None else None,
        "measurement": measurement,
    }
