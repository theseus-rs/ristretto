"""Validate conformance catalogs (v2) and produce TSV, failure, and Markdown scorecard reports."""
import argparse
import csv
import itertools
import json
import re
import sys
import tomllib
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
TESTS_ROOT = HERE.parents[1] / "tests" / "conformance"

ALL_LTS = ["8", "11", "17", "21", "25"]
BUILTIN_SETS = {
    "all": ALL_LTS,
    "jdk11_plus": ["11", "17", "21", "25"],
    "jdk17_plus": ["17", "21", "25"],
    "jdk21_plus": ["21", "25"],
    "jdk25": ["25"],
}
VALID_ORACLES = {"differential", "spec", "exit_code"}
VALID_ENGINES = {"int", "jit", "cli", "all"}
VALID_OS = {"linux", "macos", "windows"}
VALID_TOOLS = {
    "appletviewer", "jar", "jarsigner", "java", "javac", "javadoc", "javap",
    "javaws", "jdb", "jdeprscan", "jdeps", "jfr", "jimage", "jlink", "jmod",
    "jnativescan", "jshell", "keytool", "serialver",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def case_dir_name(id_prefix: str, case_id: str) -> str:
    suffix = case_id[len(id_prefix):] if id_prefix and case_id.startswith(id_prefix) else case_id
    normalized = suffix.replace(".", "_").replace("-", "_").lower()
    if normalized and normalized[0].isdigit():
        return "s" + normalized
    return normalized


def values(selector, sets, parents=()):
    items = [selector] if isinstance(selector, str) else selector
    require(
        isinstance(items, list) and items and all(isinstance(s, str) and s for s in items),
        f"expected nonempty dimension values, got {items!r}",
    )
    expanded = []
    for item in items:
        if item.startswith("$"):
            require(item not in parents, f"cyclic dimension set {item}")
            name = item[1:]
            require(name in sets, f"unknown dimension set {item}")
            expanded.extend(values(sets[name], sets, parents + (item,)))
        else:
            expanded.append(item)
    require(len(expanded) == len(set(expanded)), f"duplicate dimension values in {selector}")
    return expanded


def evidence(fixture: Path, location: str) -> str:
    filename, symbol = location.split("#")
    path = (fixture / filename).resolve()
    require(path.is_relative_to(fixture), f"evidence outside fixture: {location}")
    require(path.is_file(), f"missing evidence file {path}")
    # Anchor on a method declaration rather than a call or unstable line number.
    pattern = rf"(?m)^\s*(?:[\w<>\[\].?,@]+\s+)+{re.escape(symbol)}\s*\([^;{{}}]*\)\s*(?:throws [\w.,\s]+)?\{{"
    require(re.search(pattern, path.read_text()), f"missing method {path}#{symbol}")
    return f"{path.relative_to(TESTS_ROOT).as_posix()}#{symbol}"


def parse_xfails(case: dict, sets: dict, versions: list[str], key: str, is_tool: bool) -> dict[tuple[str, str], str]:
    mapping = {}
    for entry in case.get("xfail", []):
        x_javas = values(entry["java"], sets)
        require(set(x_javas) <= set(versions), f"{key}: xfail java {x_javas} not subset of case java {versions}")
        raw_engines = values(entry["engine"], sets)
        require(set(raw_engines) <= VALID_ENGINES, f"{key}: invalid xfail engine {raw_engines}")
        if is_tool:
            require(
                set(raw_engines) <= {"cli", "all"},
                f"{key}: tool case xfail engine must be cli or all, got {raw_engines}",
            )
            engines = ["cli"]
        else:
            require(
                "cli" not in raw_engines,
                f"{key}: non-tool case cannot use xfail engine 'cli'",
            )
            engines = ["int", "jit"] if "all" in raw_engines else raw_engines
        reason = entry.get("reason", "")
        require(isinstance(reason, str) and reason.strip(), f"{key}: xfail missing reason")
        for j in x_javas:
            for e in engines:
                mapping[(j, e)] = reason
    return mapping


def catalog(path: Path, data: dict, ids: set[str]):
    require(data["version"] == 2, f"{path}: expected version = 2, got {data.get('version')!r}")
    expected_suite = path.relative_to(HERE).with_suffix("").as_posix()
    suite = data["suite"]
    require(
        suite == expected_suite,
        f"{path}: suite {suite!r} must mirror catalog path {expected_suite!r}",
    )
    id_prefix = data.get("id_prefix", "")
    inventory = data.get("inventory", True)
    require(inventory is True, f"{path}: v2 catalogs must enforce inventory = true")

    sets = {**BUILTIN_SETS, **data.get("sets", {})}
    for name in sets:
        values("$" + name, sets)

    scope = (TESTS_ROOT / suite).resolve()
    require(scope.is_relative_to(TESTS_ROOT), f"invalid suite path {scope}")

    for enum in data.get("enumeration", []):
        source = (scope / enum["source"]).resolve()
        require(source.is_relative_to(scope) and source.is_file(), f"enumeration source missing: {source}")
        pattern = re.compile(enum["pattern"])
        require(pattern.groups == 1, f"{source}: enumeration needs one capture group")
        actual = set(pattern.findall(source.read_text()))
        declared = set(values("$" + enum["set"], sets))
        require(actual == declared, f"{source}: enumeration differs by {sorted(actual ^ declared)}")

    indexed_dirs: dict[Path, str] = {}
    for case in data["case"]:
        key = case["id"]
        require(key not in ids, f"duplicate requirement ID {key}")
        ids.add(key)

        refs = [data["spec"][s] for s in case["spec"]]
        require(refs and all(s.startswith("https://") for s in refs), f"{key}: missing specification URL")

        status = case.get("status", "implemented")
        require(status in ("implemented", "planned"), f"{key}: unknown coverage status {status!r}")

        oracle = case.get("oracle", "differential")
        require(oracle in VALID_ORACLES, f"{key}: unknown oracle {oracle!r}")

        versions = values(case["java"], sets)
        require(all(v in ALL_LTS for v in versions), f"{key}: unsupported java version in {versions}")

        tool = case.get("tool")
        if tool is not None:
            require(tool in VALID_TOOLS, f"{key}: unknown tool {tool!r}")
        is_tool = tool is not None

        pipeline = case.get("pipeline", [])
        if pipeline:
            require(is_tool, f"{key}: pipeline requires tool to be set")
            require(isinstance(pipeline, list), f"{key}: pipeline must be a list of step tables")
            for idx, step in enumerate(pipeline):
                require(isinstance(step, dict), f"{key}: pipeline[{idx}] must be a table")
                step_tool = step.get("tool")
                require(step_tool in VALID_TOOLS, f"{key}: pipeline[{idx}] unknown tool {step_tool!r}")
                if "verify_with_openjdk" in step:
                    require(
                        isinstance(step["verify_with_openjdk"], bool),
                        f"{key}: pipeline[{idx}].verify_with_openjdk must be a boolean",
                    )
                if "use_openjdk" in step:
                    require(
                        isinstance(step["use_openjdk"], bool),
                        f"{key}: pipeline[{idx}].use_openjdk must be a boolean",
                    )

        headful = case.get("headful", False)
        require(isinstance(headful, bool), f"{key}: headful must be a boolean")

        skip_compile = case.get("skip_compile", False)
        require(isinstance(skip_compile, bool), f"{key}: skip_compile must be a boolean")

        match_engine = case.get("match_engine", False)
        require(isinstance(match_engine, bool), f"{key}: match_engine must be a boolean")

        os_filter = case.get("os")
        if os_filter is not None:
            require(os_filter in VALID_OS, f"{key}: invalid os {os_filter!r}")

        cache_ref = case.get("cache_reference")
        if cache_ref is not None:
            require(isinstance(cache_ref, bool), f"{key}: cache_reference must be a boolean")

        native_libs = case.get("native_libs", [])
        require(
            isinstance(native_libs, list) and all(isinstance(s, str) and s.endswith(".c") for s in native_libs),
            f"{key}: native_libs must be a list of .c source filenames",
        )

        xfails = parse_xfails(case, sets, versions, key, is_tool)

        dir_name = case_dir_name(id_prefix, key)
        fixture_rel = f"{suite}/{dir_name}"
        sources = []

        if status == "implemented":
            require("fixture" not in case, f"{key}: v2 derives fixture path deterministically from id")
            fixture = (scope / dir_name).resolve()
            is_module_case = "main_module" in case
            if is_tool:
                require(
                    fixture.is_relative_to(scope) and fixture.is_dir(),
                    f"{key}: expected tool fixture directory {fixture}",
                )
            elif is_module_case:
                modules_dir = fixture / "modules"
                require(
                    fixture.is_relative_to(scope)
                    and modules_dir.is_dir()
                    and any(modules_dir.rglob("module-info.java")),
                    f"{key}: expected JPMS module fixture with modules/*/module-info.java in {fixture}",
                )
            else:
                require(
                    fixture.is_relative_to(scope) and (fixture / "Test.java").is_file(),
                    f"{key}: expected 1:1 fixture {fixture / 'Test.java'}",
                )
            for lib_src in native_libs:
                lib_path = (fixture / lib_src).resolve()
                require(
                    lib_path.is_relative_to(fixture) and lib_path.is_file(),
                    f"{key}: missing native_libs source {lib_src} in {fixture}",
                )
            require(
                fixture not in indexed_dirs,
                f"{key}: duplicate 1:1 directory {fixture} (already owned by {indexed_dirs.get(fixture)})",
            )
            indexed_dirs[fixture] = key
            if is_tool:
                ev_list = case.get("evidence", [])
                sources = [evidence(fixture, entry) for entry in ev_list] if ev_list else [f"{fixture_rel}#tool:{tool}"]
            else:
                ev_list = case.get("evidence", [] if is_module_case else ["Test.java#main"])
                sources = [evidence(fixture, entry) for entry in ev_list]
            require(sources, f"{key}: missing executable evidence")
        else:
            require("fixture" not in case and "evidence" not in case, f"{key}: planned case must not cite fixture/evidence")
            fixture_rel = ""

        axes = {k: values(v, sets) for k, v in case.get("axes", {}).items()}
        reserved = {
            "id", "suite", "status", "fixture", "java", "expected",
            "evidence", "spec", "fixture_int", "fixture_jit",
        }
        require(not reserved.intersection(axes), f"{key}: axis shadows a catalog column")
        axes = {"java": versions, **axes}

        rules = []
        shared = data["rules"][case["rules"]] if "rules" in case else []
        for rule in case.get("override", []) + shared:
            when = {k: values(v, sets) for k, v in rule["when"].items()}
            require(
                when and all(k in axes and set(vals) <= set(axes[k]) for k, vals in when.items()),
                f"{key}: invalid condition {when}",
            )
            rules.append((when, rule["expect"]))

        used = set()
        for combination in itertools.product(*axes.values()):
            point = dict(zip(axes, combination))
            expected = case["expect"]
            for i, (when, outcome) in enumerate(rules):
                if all(point[k] in vals for k, vals in when.items()):
                    expected = outcome
                    used.add(i)
                    break
            require(isinstance(expected, str) and expected.strip(), f"{key}: missing expected outcome")
            yield {
                "id": key,
                "suite": suite,
                "status": status,
                "fixture": fixture_rel,
                **point,
                "expected": expected,
                "evidence": " ".join(sources),
                "spec": " ".join(refs),
                "_is_tool": is_tool,
                "_xfail_int": xfails.get((point["java"], "int"), ""),
                "_xfail_jit": xfails.get((point["java"], "jit"), ""),
                "_xfail_cli": xfails.get((point["java"], "cli"), ""),
            }
        require(len(used) == len(rules), f"{key}: unreachable expectation override")

    # Enforce strict 1:1 inventory on the suite directory.
    if scope.is_dir():
        has_tool_cases = any("tool" in c for c in data["case"])
        for child in sorted(scope.iterdir()):
            if child.name == "_support" or child.name.startswith("."):
                continue
            require(child.is_dir(), f"unexpected file in suite {scope}: {child}")
            if not has_tool_cases:
                require(
                    (child / "Test.java").is_file() or (child / "modules").is_dir(),
                    f"fixture directory missing Test.java or modules/: {child}",
                )
            require(
                child.resolve() in indexed_dirs,
                f"unindexed conformance fixture {child} (not mapped to any implemented case in {path})",
            )
    else:
        require(not indexed_dirs, f"{path}: suite directory missing {scope}")


def load_json_results(paths: list[Path]):
    results = {}
    diagnostics = {}
    for path in paths:
        payload = json.loads(path.read_text())
        for rec in payload.get("records", []):
            key = (rec["id"], rec["java"], rec["engine"])
            results[key] = rec["outcome"]
            if rec.get("diagnostic"):
                diagnostics[key] = rec["diagnostic"].splitlines()
            else:
                diagnostics.pop(key, None)
    return results, diagnostics


def discover_catalogs():
    paths = sorted(HERE.rglob("*.toml"))
    require(paths, f"no conformance catalogs found under {HERE}")
    return [(p, tomllib.loads(p.read_text())) for p in paths]


def print_scorecard(catalogs, case_meta, results):
    print("# Ristretto Conformance Scorecard\n")
    print("| Suite | Implemented | Planned | Anchors | " + " | ".join(f"JDK {v}" for v in ALL_LTS) + " |")
    print("|---|---:|---:|---:|" + "|".join("---:" for _ in ALL_LTS) + "|")

    totals_impl = 0
    totals_plan = 0
    for path, data in catalogs:
        suite = data["suite"]
        impl = sum(1 for c in data["case"] if c.get("status", "implemented") == "implemented")
        plan = len(data["case"]) - impl
        anchors = sum(len(v) for v in data.get("anchors", {}).values())
        totals_impl += impl
        totals_plan += plan

        cols = []
        for v in ALL_LTS:
            suite_cases = [(cid, is_t) for (cid, s, j, is_t) in case_meta if s == suite and j == v]
            if not suite_cases:
                cols.append("—")
                continue
            if not results:
                cols.append(f"{len(suite_cases)} cases")
                continue
            pairs = [
                (cid, e)
                for (cid, is_t) in suite_cases
                for e in (("cli",) if is_t else ("int", "jit"))
            ]
            counts = Counter(results.get((cid, v, e), "unobserved") for (cid, e) in pairs)
            p = counts["pass"]
            xf = counts["xfail"]
            sk = counts["skip"]
            f = counts["fail"] + counts["xpass"]
            tot = len(pairs)
            cell = f"{p}/{tot}"
            if xf:
                cell += f" ({xf} xf)"
            if sk:
                cell += f" ({sk} skip)"
            if f:
                cell += f" **{f} FAIL**"
            cols.append(cell)
        print(f"| `{suite}` | {impl} | {plan} | {anchors} | " + " | ".join(cols) + " |")

    print(f"| **Total** | **{totals_impl}** | **{totals_plan}** | | " + " | ".join("" for _ in ALL_LTS) + " |")


def export_timings(results_paths: list[Path], output_path: Path, prev_path: Path | None):
    merged: dict[str, int] = {}
    if prev_path and prev_path.is_file():
        prev_data = json.loads(prev_path.read_text(encoding="utf-8"))
        if isinstance(prev_data, dict):
            for k, v in prev_data.items():
                if isinstance(k, str) and isinstance(v, int) and v > 0:
                    merged[k] = v
    fresh: dict[str, int] = defaultdict(int)
    for path in results_paths:
        payload = json.loads(path.read_text(encoding="utf-8"))
        for rec in payload.get("records", []):
            key = f"{rec['id']}@java{rec['java']}"
            fresh[key] += max(1, int(rec.get("duration_ms", 1)))
    merged.update(fresh)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(
        json.dumps(dict(sorted(merged.items())), indent=2) + "\n",
        encoding="utf-8",
    )


def merge_ref_cache(input_paths: list[Path], output_path: Path, refresh: bool):
    merged: dict[str, list] = {}
    for path in input_paths:
        if path.is_dir():
            files = sorted(p for p in path.iterdir() if p.is_file() and p.suffix == ".json")
        elif path.is_file():
            files = [path]
        else:
            continue
        for file_path in files:
            try:
                data = json.loads(file_path.read_text(encoding="utf-8"))
            except (OSError, ValueError):
                continue
            if isinstance(data, dict) and data.get("version") == 1 and isinstance(data.get("entries"), dict):
                if not refresh or file_path.name.startswith("ref-cache-updates"):
                    merged.update(data["entries"])
    if not merged:
        return
    output_path.parent.mkdir(parents=True, exist_ok=True)
    payload = {"version": 1, "entries": dict(sorted(merged.items()))}
    output_path.write_text(json.dumps(payload, separators=(",", ":")), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    output = parser.add_mutually_exclusive_group()
    output.add_argument("--failures", action="store_true", help="export failure/xpass diagnostics as TSV")
    output.add_argument("--tsv", action="store_true", help="write expanded condition rows as TSV")
    output.add_argument("--scorecard", action="store_true", help="write per-suite, per-JDK Markdown scorecard")
    output.add_argument("--export-timings", type=Path, help="export merged per-(id,java) duration_ms map JSON")
    output.add_argument("--merge-ref-cache", type=Path, help="merge reference cache snapshots and shard updates")
    parser.add_argument("--prev-timings", type=Path, help="optional previous timings.json to preserve")
    parser.add_argument("--ref-cache-input", type=Path, action="append", default=[], help="ref-cache dir or update JSON")
    parser.add_argument("--ref-cache-refresh", action="store_true", help="discard prior ref-cache entries and keep only updates")
    parser.add_argument("--id", help="select a single requirement after validating all catalogs")
    parser.add_argument("--results", type=Path, action="append", default=[], help="conformance.rs JSON report(s)")
    args = parser.parse_args()

    if args.export_timings:
        export_timings(args.results, args.export_timings, args.prev_timings)
        return
    if args.merge_ref_cache:
        merge_ref_cache(args.ref_cache_input, args.merge_ref_cache, args.ref_cache_refresh)
        return

    catalogs = discover_catalogs()
    ids = set()
    case_meta = set()
    dimensions = set()
    count = 0
    impl_ids = set()
    planned_ids = set()

    for path, data in catalogs:
        for row in catalog(path, data, ids):
            if args.id and row["id"] != args.id:
                continue
            count += 1
            dimensions.update(k for k in row if not k.startswith("_"))
            if row["status"] == "implemented":
                impl_ids.add(row["id"])
                case_meta.add((row["id"], row["suite"], row["java"], row["_is_tool"]))
            else:
                planned_ids.add(row["id"])

    if args.id:
        require(args.id in ids, f"unknown requirement {args.id}")
    require(count, "no coverage records")

    results, diagnostics = load_json_results(args.results)

    if args.scorecard:
        print_scorecard(catalogs, case_meta, results)
    elif args.failures:
        require(args.results, "--failures requires at least one --results JSON file")
        writer = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
        writer.writerow(["id", "java", "engine", "outcome", "diagnostic"])
        selected_pairs = {(cid, j) for (cid, _s, j, _t) in case_meta}
        for (cid, java, engine), outcome in sorted(results.items()):
            if (cid, java) in selected_pairs and outcome in ("fail", "xpass"):
                for msg in diagnostics.get((cid, java, engine), [""]):
                    writer.writerow([cid, java, engine, outcome, msg])
    elif args.tsv:
        first = ["id", "suite", "status", "fixture", "java"]
        last = ["expected", "evidence", "spec", "fixture_int", "fixture_jit", "fixture_cli"]
        fields = first + sorted(dimensions.difference(first, last)) + last
        writer = csv.DictWriter(sys.stdout, fields, delimiter="\t", lineterminator="\n")
        writer.writeheader()
        ids.clear()
        for path, data in catalogs:
            for row in catalog(path, data, ids):
                if args.id and row["id"] != args.id:
                    continue
                is_t = row.pop("_is_tool", False)
                row.pop("_xfail_int", None)
                row.pop("_xfail_jit", None)
                row.pop("_xfail_cli", None)
                if is_t:
                    row["fixture_int"] = ""
                    row["fixture_jit"] = ""
                    row["fixture_cli"] = results.get((row["id"], row["java"], "cli"), "unobserved")
                else:
                    row["fixture_int"] = results.get((row["id"], row["java"], "int"), "unobserved")
                    row["fixture_jit"] = results.get((row["id"], row["java"], "jit"), "unobserved")
                    row["fixture_cli"] = ""
                writer.writerow(row)
    else:
        total_reqs = 1 if args.id else len(ids)
        print(
            f"{total_reqs} requirements ({len(impl_ids)} implemented, {len(planned_ids)} planned), "
            f"{count} conditions, {len(case_meta)} case/JDK runs across {len(catalogs)} catalogs"
        )
        if args.results:
            counts = Counter(
                results.get((cid, j, e), "unobserved")
                for (cid, _s, j, is_t) in case_meta
                for e in (("cli",) if is_t else ("int", "jit"))
            )
            print(dict(counts))


if __name__ == "__main__":
    try:
        main()
    except (KeyError, OSError, ValueError) as error:
        sys.exit(str(error))
