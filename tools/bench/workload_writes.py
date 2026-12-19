"""Compare paired concurrent stage reports from the same closed graph and system."""
import argparse
import json
from pathlib import Path
from statistics import median

from bench import Failure, require
from workload_report import exact, validate


def sample(report):
    item = report["stages"]["concurrent"]
    require(item["status"] == "complete" and item["process"]["exit"] == 0, "failed writer stage")
    exact(item["fileBefore"], item["fileAfter"], "fixture checksum after writer stage")
    count = report["samples"]
    size = item["fileBefore"]["bytes"]
    counts = validate("concurrent", item["worker"], report["input"], count, size)
    require(not counts["notSuccessful"] and not counts["warmupFailures"], "incomplete writes")
    exact(item["counts"], counts, "writer denominator")
    timings = item["worker"]["result"]["measurements"]["shortWrite"]
    writes = item["process"]["writeBytes"] - item["stdoutBytes"]
    require(writes > 0, "missing process I/O counters")
    identity = {
        key: report[key] for key in ("os", "architecture", "samples", "input", "lockSha256",
                                     "externalLimitBytes", "externalLimitContext")
    }
    identity.update(file=item["fileBefore"], ioSource=item["process"]["ioSource"])
    observation = {
        "processWriteBytesExcludingStdout": writes,
        "firstCommitNs": timings.get("warmupNs", [None])[0],
        "p50Ns": timings["latencyNs"]["p50"], "p95Ns": timings["latencyNs"]["p95"],
        "p99Ns": timings["latencyNs"]["p99"], "maxNs": timings["latencyNs"]["max"],
    }
    return identity, item["executableSha256"], observation


def summarize(samples):
    hashes = {entry[1] for entry in samples}
    require(len(hashes) == 1, "different binaries within a group")
    rows = [entry[2] for entry in samples]
    medians = {}
    for key in rows[0]:
        values = [row[key] for row in rows]
        medians[key] = None if None in values else median(values)
    return {"executableSha256": hashes.pop(), "runs": rows, "medians": medians}


def compare(before, after):
    require(before and len(before) == len(after), "expected equal non-empty groups")
    a = [sample(report) for report in before]
    b = [sample(report) for report in after]
    identity = a[0][0]
    for current, _, _ in a + b:
        exact(current, identity, "platform, fixture, lock, I/O source or limit")
    baseline, candidate = summarize(a), summarize(b)
    require(baseline["executableSha256"] != candidate["executableSha256"], "same binary in both groups")
    key = "processWriteBytesExcludingStdout"
    # Both sides include the identical private graph copy and open/close work.
    # This is a process-level delta, not physical device writes per transaction.
    delta = candidate["medians"][key] - baseline["medians"][key]
    return {"context": identity, "before": baseline, "after": candidate,
            "medianProcessWriteDeltaBytes": delta,
            "normalizedDeltaBytesPerCommit": delta / (identity["samples"] + 5)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("before", "after"):
        parser.add_argument("--" + key, nargs="+", required=True, type=Path)
    args = parser.parse_args()
    try:
        before = [json.loads(p.read_bytes()) for p in args.before]
        after = [json.loads(p.read_bytes()) for p in args.after]
        print(json.dumps(compare(before, after), indent=2))
    except (Failure, OSError, ValueError, KeyError, IndexError, TypeError) as error:
        parser.error(f"cannot compare writer reports ({error})")
