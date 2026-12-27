"""Recompute AB/BA disk-session statistics offline from v1 reports with CPU counters."""
import argparse
from collections import Counter
from datetime import datetime, timedelta
from fractions import Fraction
import hashlib
import json
from pathlib import Path
import re
from statistics import median

from bench import Failure, fingerprint, require
from compare_sessions import CLOCK_SLACK_SECONDS, DRIVER, METER, SIDES, measure, schedule, summarize
from disk_session import requests, transcript
from result_json import read_object
from workload_report import SIZES, check_session_terminal, exact, signature


def _read(path):
    require(not path.is_symlink() and path.is_file(), f"expected a regular file: {path.name}")
    return read_object(path.read_bytes())


def _digest(value, length=64):
    require(isinstance(value, str) and re.fullmatch("[0-9a-f]{%d}" % length, value),
            "invalid revision or digest")


def _plan(common):
    require(isinstance(common["arch"], str) and common["arch"], "missing architecture")
    fixture = common["fixture"]
    given = fixture["input"]
    scale = next((k for k, n in SIZES.items() if n == given["nodes"]), None)
    distribution = given["distribution"]
    require(scale and distribution in ("uniform", "long-tail"), "unsupported fixture")
    spec = signature(scale, distribution)
    exact(given, spec, "fixture specification")
    _digest(fixture["sha256"])
    require(type(fixture["bytes"]) is int and fixture["bytes"] > 0, "invalid fixture size")
    plan = list(requests(spec))
    script = "".join(json.dumps(row, separators=(",", ":")) + "\n"
                     for row in transcript(plan)).encode()
    exact(common["inputSha256"], hashlib.sha256(script).hexdigest(), "input digest")
    # Check the audited owner against the independent expectation for operation 1.
    info = common["initial"]
    require(isinstance(info, dict), "invalid initial frame")
    expected = plan[0][1][2]
    check_session_terminal("info", info, expected)
    exact(info["format"], 2, "indexed fixture format")
    require(type(info["epoch"]) is int and info["epoch"] >= 0, "invalid epoch")
    exact(info["limits"]["maxGraphBytes"], 2**32, "graph limit")
    require(type(info["logicalBytes"]) is int and 0 < info["logicalBytes"] <= 2**32,
            "invalid logical size")
    return spec, Counter(k for k, _ in plan), len(script)


def _counters(report, length):
    p = report["process"]
    require("timeoutSeconds" not in p, "session timed out")
    exact(p["streamFileBytes"]["stdin"], length, "stdin length")
    exact(p["streamFileBytes"]["stderr"], 0, "diagnostic bytes")
    exact(report["stderr"], "", "diagnostics")
    _digest(report["outputSha256"])
    if report["os"] == "Windows":
        exact(report["limitContext"], "Windows Job Object process committed memory", "limit source")
        exact(p["rssSource"], "PeakWorkingSetSize", "RSS source")
        exact(p["ioSource"], "GetProcessIoCounters transfer counts", "I/O source")
        fields = ("readBytes", "writeBytes")
    else:
        exact(report["limitContext"], "Linux RLIMIT_AS virtual address space", "limit source")
        exact(p["rssSource"], "wait4 ru_maxrss", "RSS source")
        fields = ("readBytes", "writeBytes", "physicalReadBytes", "physicalWriteBytes",
                  "cancelledWriteBytes")
        if "ioUnavailable" in p:
            require(isinstance(p["ioUnavailable"], str) and p["ioUnavailable"]
                    and all(k not in p for k in (*fields, "ioSource")), "inconsistent I/O status")
            return
        sources = ("/proc/pid/io rchar,wchar", "/proc/self/io wait4 delta minus probe rchar")
        require(p["ioSource"] in sources, "invalid Linux I/O source")
    require("ioUnavailable" not in p and all(type(p[k]) is int and 0 <= p[k] < 2**64 for k in fields),
            "invalid I/O counters")


def paired_metric(a, b):
    require(len(a) == len(b) and a, "expected complete pairs")
    # Preserve all pairs. A zero denominator makes the paired ratio undefined.
    ma, mb = median(a), median(b)
    result = dict(baselineMedian=ma, candidateMedian=mb, medianRatio=mb / ma if ma else None,
                  baselineMax=max(a), candidateMax=max(b), baselineMaxPair=a.index(max(a)) + 1,
                  candidateMaxPair=b.index(max(b)) + 1, fasterPairs=sum(y < x for x, y in zip(a, b)),
                  pairedRatio=None, worstRatio=None, worstPair=None)
    if all(a):
        ratios = [Fraction(y) / Fraction(x) for x, y in zip(a, b)]
        worst = max(ratios)
        result.update(pairedRatio=float(median(ratios)), worstRatio=float(worst),
                      worstPair=ratios.index(worst) + 1)
    return result


def review(path, swap=False):
    summary = _read(path / "summary.json")
    exact(summary["version"], 1, "format")
    pairs, runs, builds = (summary[k] for k in ("pairs", "runs", "builds"))
    require(type(pairs) is int and isinstance(runs, list) and len(runs) == 2 * pairs,
            "incomplete pairs")
    require(isinstance(builds, dict), "invalid build identities")
    exact(sorted(builds), sorted(SIDES), "build labels")
    for build in builds.values():
        _digest(build["revision"], 40)
        _digest(build["sha256"])
    common = summary["common"]
    spec, counts, length = _plan(common)
    driver, meter = fingerprint(DRIVER), fingerprint(METER)
    exact(summary["meterSha256"], meter, "process meter")
    order = list(schedule(pairs))
    names = {f"{i:02}-{s}.json" for i, s in order} | {"summary.json"}
    require({p.name for p in path.glob("*.json")} == names, "unexpected report set")
    grouped = {s: [] for s in SIDES}
    previous = None
    for saved, (pair, side) in zip(runs, order):
        # Only use the canonical schedule to locate the raw reports.
        name = f"{pair:02}-{side}.json"
        raw = _read(path / name)
        require("error" not in raw, "unexpected failure report")
        exact(raw["meterSha256"], meter, "process meter")
        actual, sample = measure(raw, builds[side], driver, spec, counts)
        exact(actual, common, f"{name} context")
        exact(saved, dict(pair=pair, side=side, report=name, **sample), f"{name} measurement")
        _counters(raw, length)
        # Each driver timestamps its report before launching the measured child.
        # The next driver starts only after that child has been reaped.
        started = datetime.fromisoformat(raw["utc"])
        require(started.utcoffset() == timedelta(0), "invalid UTC")
        if previous is not None:
            last_start, duration = previous
            gap = (started - last_start).total_seconds()
            require(gap > 0 and gap + CLOCK_SLACK_SECONDS >= duration,
                    f"out-of-order or overlapping runs: {name}")
        previous = (started, sample["seconds"])
        grouped[side].append(sample)
    exact(summary["summary"], summarize(runs), "summary")
    # Swap only after verifying the original order. The reciprocal of a median
    # is not generally the median of the reciprocals for an even pair count.
    left, right = SIDES[::-1] if swap else SIDES
    metrics = {}
    for key in ("openMs", "seconds"):
        metrics[key] = paired_metric([r[key] for r in grouped[left]], [r[key] for r in grouped[right]])

    def cpu(side):
        return [r["userCpuSeconds"] + r["systemCpuSeconds"] for r in grouped[side]]

    metrics["cpuSeconds"] = paired_metric(cpu(left), cpu(right))
    return dict(pairs=pairs, builds=dict(baseline=builds[left], candidate=builds[right]),
                os=common["os"], arch=common["arch"], fixture=common["fixture"],
                operations=sum(counts.values()), metrics=metrics)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="directory containing summary.json and all runs")
    parser.add_argument("--swap", action="store_true", help="report the original baseline as candidate")
    args = parser.parse_args()
    try:
        print(json.dumps(review(args.directory, args.swap), allow_nan=False, indent=2))
    except (Failure, OSError, KeyError, ValueError, TypeError, OverflowError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
