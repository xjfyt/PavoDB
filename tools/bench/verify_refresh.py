"""Recheck v3 refresh profiles and compare alternating pairs without rerunning a worker."""
import argparse
from datetime import datetime, timedelta
from glob import glob
import hashlib
import json
from pathlib import Path
import re
from statistics import median

from bench import Failure, require
from compare_sessions import CLOCK_SLACK_SECONDS, SIDES, schedule
from refresh_index import INDEX, PER_UPDATE, PUBLISH, QUERY_SEED, SIZES, UPDATES, WIDTHS, WINDOW, summarize
from result_json import read_object
from verify_sessions import paired_metric
from workload_report import exact


def _digest(value, length=64):
    require(isinstance(value, str) and re.fullmatch(f"[a-f0-9]{{{length}}}", value),
            "invalid revision or digest")


def _signature(m):
    # Only omit the named timing fields at their actual positions. Include
    # every ranked ID and budget charge, not just Recall@10 or p95 costs.
    stable = dict(m)
    del stable["recoveryNs"]
    stable["samples"] = []
    for sample in m["samples"]:
        row = dict(sample)
        del row["windowNs"]
        row["stages"] = dict(sample["stages"])
        for key in ("commitNs", *WINDOW, *INDEX, *PUBLISH):
            del row["stages"][key]
        row["trials"] = []
        for trial in sample["trials"]:
            item = dict(trial)
            del item["authorityNs"]
            item["runs"] = [dict(run) for run in trial["runs"]]
            for run in item["runs"]:
                del run["ns"]
            row["trials"].append(item)
        stable["samples"].append(row)
    data = json.dumps(stable, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(data.encode()).hexdigest()


def _read(path, suppliers):
    require(not path.is_symlink() and path.is_file(), f"expected regular file: {path.name}")
    with path.open("rb") as source:
        data = source.read(2 * 1024 * 1024 + 1)
    require(len(data) <= 2 * 1024 * 1024, f"profile larger than 2 MiB: {path.name}")
    report = read_object(data)
    plan = dict(status="pass", plannedSuppliers=suppliers, plannedUpdates=UPDATES,
                plannedQueries=UPDATES * PER_UPDATE, plannedWidths=WIDTHS, querySeed=QUERY_SEED)
    exact({k: report[k] for k in plan}, plan, "measurement plan")
    _digest(report["sha256"])
    _digest(report["lockSha256"])
    _digest(report["revision"], 40)
    build = {k: report[k] for k in ("sha256", "revision")}
    started = datetime.fromisoformat(report["started"])
    require(started.utcoffset() == timedelta(0), "expected UTC start")
    p = report["process"]
    common = dict(platform=report["platform"], ioSource=p["ioSource"], rssSource=p["rssSource"])
    require(all(isinstance(s, str) and s.strip() for s in common.values()), "missing measurement source")
    common["lockSha256"] = report["lockSha256"]
    exact(p["exit"], 0, "worker exit")
    streams = p["streamFileBytes"]
    size = streams["stdout"]
    require(type(size) is int and size > 0, "missing output")
    exact(streams, dict(stdin=0, stdout=size, stderr=0, total=size), "worker streams")
    require(all(type(p[k]) is int and p[k] > 0 for k in ("peakRssBytes", "writeBytes"))
            and type(p["seconds"]) in (int, float) and p["seconds"] > 0, "invalid process counters")

    m = report["measurement"]
    summary = summarize(m, suppliers, True)
    exact(report["summary"], summary, "profile summary")
    common.update(measurementSha256=_signature(m), querySha256=m["querySha256"],
                  widths=[{k: w[k] for k in ("ef", "matches", "denominator", "stepsP95", "chargedBytesP95")}
                          for w in summary["widths"]])
    values = {k: summary[k] for k in ("windowP95Ns", "exactP95Ns", "authorityP95Ns", "recoveryNs")}
    values.update(seconds=p["seconds"], peakRssBytes=p["peakRssBytes"],
                  windowNs=median(row["windowNs"] for row in m["samples"]))
    for key, p95 in summary["phaseP95Ns"].items():
        values[key] = median(row["stages"][key] for row in m["samples"])
        values[key[:-2] + "P95Ns"] = p95
    for width in summary["widths"]:
        values[f"ef{width['ef']}P95Ns"] = width["p95Ns"]
    return started, build, common, values


def review(baseline, candidate, pairs, suppliers):
    require(type(pairs) is int and len(baseline) == len(candidate) == pairs, "wrong number of pairs")
    require(type(suppliers) is int and suppliers in SIZES, "invalid supplier count")
    order = [side for _, side in schedule(pairs)]
    common, builds, runs = None, {}, []
    for paths in zip(baseline, candidate):
        for side, path in zip(SIDES, paths):
            start, build, scope, values = _read(path, suppliers)
            require(builds.setdefault(side, build) == build, f"changed {side} worker")
            if len(builds) == 2:
                require(builds["baseline"]["sha256"] != builds["candidate"]["sha256"],
                        "identical worker bytes")
            if common is None:
                common = scope
            require(common == scope, "different platform, lock, counters or non-timing measurements")
            runs.append((start, side, values))

    runs.sort(key=lambda r: r[0])
    first = runs[0][1]
    if first != SIDES[0]:
        order = [SIDES[1] if s == SIDES[0] else SIDES[0] for s in order]
    require([s for _, s, _ in runs] == order, "expected alternating AB/BA pairs")
    for (started, _, values), (after, _, _) in zip(runs, runs[1:]):
        gap = (after - started).total_seconds()
        require(gap > 0 and gap + CLOCK_SLACK_SECONDS >= values["seconds"],
                "repeated or overlapping run")
    grouped = [[m for _, s, m in runs if s == side] for side in SIDES]
    metrics = {k: paired_metric(*[[m[k] for m in group] for group in grouped]) for k in runs[0][2]}
    return dict(pairs=pairs, suppliers=suppliers, firstSide=first, builds=builds, common=common,
                metrics=metrics)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--pairs", required=True, type=int)
    parser.add_argument("--suppliers", required=True, type=int, choices=SIZES)
    for side in SIDES:
        parser.add_argument("--" + side, required=True, nargs="+", help="files or quoted glob patterns")
    args = parser.parse_args()

    def paths(patterns):
        for pattern in patterns:
            matches = [pattern] if Path(pattern).is_file() else glob(pattern)
            require(matches, f"no files for {pattern}")
            yield from map(Path, matches)

    try:
        report = review(list(paths(args.baseline)), list(paths(args.candidate)), args.pairs, args.suppliers)
        print(json.dumps(report, allow_nan=False, indent=2))
    except (Failure, OSError, KeyError, ValueError, TypeError, OverflowError, AttributeError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
