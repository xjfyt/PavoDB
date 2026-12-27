"""Recompute one P1 latency report offline. Raw replies and executable bytes are not included."""
import argparse
from collections import Counter
from datetime import datetime, timedelta
import hashlib
import json
from pathlib import Path
import re

from bench import Failure, fingerprint, require
from compare_sessions import CLOCK_SLACK_SECONDS
import disk_session
from result_json import read_object
from session_latency import (ALLOCATION_SOURCE, FRAME, TOTAL, build_plan, reopen_frames,
                             reopen_script, summarize, verify_final)
import workload_process
from workload_report import SIZES, check_session_terminal, exact, signature


def _digest(value, length=64):
    require(isinstance(value, str) and re.fullmatch("[0-9a-f]{%d}" % length, value),
            "invalid revision or digest")


def _positive(value):
    return type(value) is int and 0 < value < 2**64


def _allocation(report):
    if "allocation" not in report:
        return {}
    observation = report["allocation"]
    require(type(observation) is dict and set(observation) == {"source", "samplesBytes", "closedBytes"},
            "incomplete allocation observation")
    exact(observation["source"], ALLOCATION_SOURCE[report["os"]], "allocation source")
    samples, closed = observation["samplesBytes"], observation["closedBytes"]
    require(type(samples) is list and len(samples) == 101, "invalid allocation sample count")
    # Sparse files can have holes. Filesystems can also allocate beyond EOF.
    windows = report["os"] == "Windows"
    values = [*samples, closed]
    require(all(type(n) is int and 0 <= n < 2**64 and (n < 2**63 if windows else n % 512 == 0)
                for n in values), "invalid allocation bytes")
    return dict(allocation=dict(source=observation["source"], initialBytes=samples[0],
                                lastWriteBytes=samples[-1], closedBytes=closed,
                                maxSampledBytes=max(values)))


def _plan(report):
    fixture = report["fixture"]
    given = fixture["input"]
    scale = next((k for k, n in SIZES.items() if n == given["nodes"]), None)
    distribution = given["distribution"]
    require(scale and distribution in ("uniform", "long-tail"), "unsupported fixture")
    spec = signature(scale, distribution)
    exact(given, spec, "fixture input")
    _digest(fixture["sha256"])
    require(_positive(fixture["bytes"]), "invalid fixture size")
    plan = build_plan(spec, report["pinWrites"])
    labels = [kind for kind, _ in plan]
    require(len(labels) == 1407 and labels.count("write") == 100, "unexpected P1 workload")
    exact(report["labels"], labels, "operation order")
    for key in ("planned", "verified"):
        exact(report[key], Counter(labels), key)
    exact(report["remaining"], 0, "remaining operations")
    script = "".join(json.dumps(row, separators=(",", ":")) + "\n"
                     for row in disk_session.transcript(plan)).encode()
    exact(report["inputSha256"], hashlib.sha256(script).hexdigest(), "request digest")

    info = report["initial"]
    expected = plan[0][1][2]
    check_session_terminal("info", info, expected)
    exact(info["format"], 2, "indexed fixture format")
    exact(info["limits"]["maxGraphBytes"], 2**32, "graph limit")
    require(type(info["epoch"]) is int and info["epoch"] >= 0 and _positive(info["logicalBytes"])
            and info["logicalBytes"] <= info["limits"]["maxGraphBytes"],
            "invalid epoch or logical size")
    require(type(report["statementCache"]) is bool, "invalid cache flag")
    # verify_final advances the driver's counts. Keep the original report intact.
    state = dict(initial=info, statementCache=report["statementCache"], verified=Counter(),
                 remaining=1)
    require(isinstance(report["final"], dict), "invalid final owner")
    verify_final(state, report["final"])
    return labels


def _process(proc, windows):
    exact(proc["exit"], 0, "process exit")
    require("timeoutSeconds" not in proc, "timed out")
    peak = proc["peakRssBytes"]
    require(_positive(peak) and peak <= 128 * 2**20, "invalid peak RSS")
    exact(proc["rssSource"], "PeakWorkingSetSize" if windows else "wait4 ru_maxrss", "RSS source")
    exact(proc["cpuSource"], "GetProcessTimes" if windows else "wait4", "CPU source")
    for key in ("userCpuSeconds", "systemCpuSeconds"):
        require(type(proc[key]) in (int, float) and 0 <= proc[key] < 2**64, f"invalid {key}")


def _reopen(report, windows):
    sparse, verify = report.get("sparseCopy", False), report.get("verifyReopen", False)
    require(("sparseCopy" in report) == ("verifyReopen" in report)
            and type(sparse) is bool and type(verify) is bool
            and (not sparse or (windows and verify))
            and ("reopen" in report) == verify, "invalid sparse or reopen flags")
    if verify:
        reopened = report["reopen"]
        _digest(reopened["fileSha256"])
        _digest(reopened["outputSha256"])
        require(reopened["fileSha256"] != report["fixture"]["sha256"],
                "reopened copy matches fixture despite updates")
        require(reopened["outputSha256"] != report["outputSha256"],
                "reopen output matches writable session")
        exact(reopened["verifiedNodes"], 3, "reopened node count")
        proc = reopened["process"]
        _process(proc, windows)
        require(type(proc["seconds"]) in (int, float) and 0 < proc["seconds"] < 2**64,
                "invalid reopen duration")
        sizes = proc["streamFileBytes"]
        # workload_process writes the UTF-8 script to a binary stream on both platforms.
        exact(sizes["stdin"], len(reopen_script().encode("utf-8")), "reopen input length")
        frames = reopen_frames(report["initial"])
        minimum = sum(len(json.dumps(f, separators=(",", ":")).encode("utf-8")) + 1 for f in frames)
        # Info may contain more fields. Each frame includes its final LF in the bound.
        require(_positive(sizes["stdout"]) and minimum <= sizes["stdout"] <= len(frames) * FRAME,
                "invalid reopen output length")
        exact(sizes["stderr"], 0, "reopen diagnostics")
        exact(sizes["total"], sizes["stdin"] + sizes["stdout"], "reopen stream total")
    return sparse, verify


def review(path):
    require(not path.is_symlink() and path.is_file(), "expected a regular report")
    with path.open("rb") as src:
        raw = src.read(TOTAL + 1)
    require(len(raw) <= TOTAL, "oversized report")
    report = read_object(raw)
    require(report["status"] == "PASS" and "error" not in report, "expected a passing report")
    _digest(report["revision"], 40)
    for key in ("cliSha256", "driverSha256", "markerSha256", "outputSha256"):
        _digest(report[key])
    exact(report["planSha256"], fingerprint(Path(disk_session.__file__)), "request planner")
    exact(report["meterSha256"], fingerprint(Path(workload_process.__file__)), "process meter")
    for key in ("sourceUnchanged", "markerUnchanged", "cliUnchanged"):
        exact(report[key], True, key)
    require(datetime.fromisoformat(report["utc"]).utcoffset() == timedelta(0), "invalid UTC")
    require(report["os"] in ("Linux", "Windows") and isinstance(report["arch"], str)
            and report["arch"], "unknown platform")
    windows = report["os"] == "Windows"
    exact(report["limitBytes"], 128 * 2**20, "process limit")
    exact(report["limitContext"], "Windows Job Object process committed memory" if windows
          else "Linux RLIMIT_AS virtual address space", "limit source")
    require(_positive(report["timeoutSeconds"]) and report["timeoutSeconds"] <= 86400,
            "invalid timeout")
    clock = report["clock"]
    require(clock["monotonic"] is True and clock["adjustable"] is False
            and type(clock["resolution"]) in (int, float) and 0 < clock["resolution"] <= 1,
            "invalid timer")

    labels = _plan(report)
    lengths, samples = report["fileBytes"], report["responseNs"]
    require(isinstance(lengths, list) and len(lengths) == 101 and all(map(_positive, lengths))
            and _positive(report["closedFileBytes"]), "invalid file lengths")
    exact(lengths[0], report["fixture"]["bytes"], "initial file length")
    require(isinstance(samples, list) and len(samples) == len(labels)
            and all(map(_positive, samples)), "invalid response samples")
    stats = summarize(labels, samples)
    exact(report["latencyNs"], stats, "latency statistics")
    proc = report["process"]
    _process(proc, windows)
    elapsed = proc["elapsedNs"]
    require(_positive(elapsed) and sum(samples) <= elapsed, "impossible response times")
    # Opening can start before timing the first info but must finish before operation 2.
    opened = report["initial"]["openMs"]
    require(type(opened) in (int, float) and 0 < opened < 2**64 and
            opened / 1000 <= (elapsed - sum(samples[1:])) / 1e9 + CLOCK_SLACK_SECONDS,
            "impossible open time")
    sparse, verify = _reopen(report, windows)
    writes = [ns for kind, ns in zip(labels, samples) if kind == "write"]
    return dict(revision=report["revision"], os=report["os"], operations=len(labels),
                pinWrites=report["pinWrites"], statementCache=report["statementCache"],
                sparseCopy=sparse, verifyReopen=verify, elapsedNs=elapsed,
                writeNs=stats["write"], slowestWrite=writes.index(max(writes)) + 1,
                **_allocation(report))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path, help="JSON file from session_latency.py")
    args = parser.parse_args(argv)
    try:
        print(json.dumps(review(args.report), allow_nan=False, indent=2))
    except (Failure, OSError, KeyError, ValueError, TypeError, OverflowError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
