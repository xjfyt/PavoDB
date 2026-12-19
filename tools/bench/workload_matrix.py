"""Audit a complete, single-platform K0 workload matrix without pooling different operations."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import sys

from bench import Failure, require
from workload_report import SIZES, empty_counts, exact, signature, validate

DISTRIBUTIONS = ("uniform", "long-tail")
SAMPLES = 1000
IDENTITY = ("os", "architecture", "python", "revision", "lockSha256", "driverSha256",
            "cache", "redbCacheBytesPerHandle", "externalLimitContext")


def schedule(scale, track):
    if track == "point":
        return ["point"]
    setup = ["seed", "rebuild"] if scale == "large" else ["prepare"]
    return setup + ["verify", "read", "reopen", "concurrent"]


def add_counts(counts):
    rows = list(counts)
    return {k: sum(c[k] for c in rows) for k in empty_counts("read", SAMPLES)}


def pairwise_unique(pairs):
    require(len(dict(pairs)) == len(pairs), "duplicate JSON key")
    return dict(pairs)


def quantiles(times):
    if times is None:
        return None
    return {k: times[k] for k in ("p50", "p95", "p99", "max")}


def check_file(metadata, expected):
    exact(metadata["input"], expected, "graph parameters")
    require(type(metadata["bytes"]) is int and metadata["bytes"] > 0 and
            re.fullmatch("[0-9a-f]{64}", metadata["sha256"]), "invalid graph identity")


def check_targets(stage, item, expected, record):
    # Recompute from quantiles already checked against the raw samples.
    # A slow but valid measurement must retain its real outcome.
    if (stage == "read" and expected["nodes"] == SIZES["medium"]
            and item["status"] == "complete"):
        ops = record["operations"]
        targets = {
            "pointP95AtMost2ms": ops["point"]["latencyNs"]["p95"] <= 2_000_000,
            "twoHopP95AtMost30ms": ops["twoHop"]["latencyNs"]["p95"] <= 30_000_000,
        }
        if "provisionalTargets" in item:
            exact(item["provisionalTargets"], targets, "medium read targets")
        record["provisionalTargets"] = targets
    else:
        require("provisionalTargets" not in item, "unexpected targets for this stage")


def check_stage(stage, item, expected):
    require(item["status"] in ("complete", "failed"), "unfinished stage")
    record = {key: item[key] for key in ("status", "counts", "process", "executableSha256")}
    process = item["process"]
    require(re.fullmatch("[0-9a-f]{64}", item["executableSha256"]), "invalid executable digest")
    for key in ("peakRssBytes", "readBytes", "writeBytes"):
        require(type(process[key]) is int and process[key] >= 0, f"invalid {key}")
    if stage not in ("prepare", "seed"):
        check_file(item["fileBefore"], expected)
    if "worker" in item:
        after = item["fileAfter"]
        check_file(after, expected)
        if stage not in ("prepare", "seed", "rebuild"):
            exact(after, item["fileBefore"], "graph changed")
        counts = validate(stage, item["worker"], expected, SAMPLES, after["bytes"])
        result = dict(item["worker"].get("result", {}))
        operations = result.pop("measurements", {})
        if operations:
            record["operations"] = {
                op: dict(successful=series["successful"], failed=series["failed"],
                         latencyNs=quantiles(series["latencyNs"]),
                         firstRowNs=quantiles(series["firstRowNs"]))
                for op, series in operations.items()}
        if result:
            record["details"] = result
    else:
        counts = empty_counts(stage, SAMPLES)
        require(item["status"] == "failed" and bool(item.get("error")), "missing worker evidence")
    exact(item["counts"], counts, "stage totals")
    if item["status"] == "complete":
        require(process["exit"] == 0 and "timeoutSeconds" not in process
                and counts["notSuccessful"] == counts["warmupFailures"] == 0,
                "successful stage has failures")
    else:
        record["error"] = item["error"]
    check_targets(stage, item, expected, record)
    return record


def group_key(data, track):
    spec = data["input"]
    scale = next((s for s, n in SIZES.items() if n == spec["nodes"]), None)
    skew = spec["distribution"]
    require(scale and skew in DISTRIBUTIONS, "unexpected fixture")
    exact(spec, signature(scale, skew), "input")
    require(data["samples"] == SAMPLES and data["smokeOnly"] is False, "not a full sample")
    require(data["status"] in ("complete", "partial", "failed") and data.get("finishedUtc"),
            "unfinished report")
    limit = data["externalLimitBytes"]
    require(type(limit) is int and limit > 0 and data["externalLimitContext"],
            "missing external cap declaration")
    require(data["stages"] and set(data["stages"]) <= set(schedule(scale, track)),
            "unexpected or mixed track")
    return scale, skew


def summarize(paths, track):
    identity = {}
    collected = {}
    sources = {}
    binaries = {}
    for path in paths:
        contents = path.read_bytes()
        data = json.loads(contents, object_pairs_hook=pairwise_unique)
        group = group_key(data, track)
        cohort = {k: data[k] for k in IDENTITY}
        if not identity:
            identity = cohort
        exact(identity, cohort, "platform or build identity changed")
        digest = hashlib.sha256(contents).hexdigest()
        sources[digest] = path.name
        seen = collected.setdefault(group, {})
        for stage, item in data["stages"].items():
            require(stage not in seen, f"duplicate {group} {stage}")
            binary = stage if stage in ("seed", "rebuild") else "worker"
            exact(binaries.setdefault(binary, item["executableSha256"]), item["executableSha256"],
                  f"{binary} binary changed")
            row = check_stage(stage, item, data["input"])
            if "logicalBytesExceedDeclaredLimit" in item:
                require(stage in ("point", "verify") and row["status"] == "complete",
                        "unexpected logical size comparison")
                details = row["details"]
                logical = (details["point"] if stage == "point" else details)["logicalBytes"]
                exact(item["logicalBytesExceedDeclaredLimit"], logical > data["externalLimitBytes"],
                      "logical size comparison")
            row.update(reportSha256=digest, externalLimitBytes=data["externalLimitBytes"])
            seen[stage] = (row, item.get("fileBefore"), item.get("fileAfter"))
        exact(data["totals"], add_counts(v["counts"] for v in data["stages"].values()),
              "report totals")
        failed = any(item["status"] == "failed" for item in data["stages"].values())
        exact(data["status"] == "failed", failed, "report status")
    graphs = []
    for scale in SIZES:
        for skew in DISTRIBUTIONS:
            seen = collected.get((scale, skew), {})
            stages = schedule(scale, track)
            require(set(seen) == set(stages), f"missing stages for {scale} {skew}")
            current = None
            rows = {}
            for stage in stages:
                row, before, after = seen[stage]
                if current is not None:
                    exact(before, current, "input changed between stages")
                current = after or before
                rows[stage] = row
            graphs.append(dict(scale=scale, distribution=skew, file=current, stages=rows,
                               totals=add_counts(r["counts"] for r in rows.values())))
    totals = add_counts(graph["totals"] for graph in graphs)
    exact(totals["planned"], 12000 if track == "point" else 54000, "matrix denominator")
    failed = any(r["status"] == "failed" for g in graphs for r in g["stages"].values())
    return dict(version=1, track=track, platform=identity, sources=sources,
                status="FAIL" if failed else "PASS", totals=totals, graphs=graphs)


def main():
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    cli.add_argument("files", nargs="+", type=Path)
    cli.add_argument("--track", required=True, choices=("baseline", "point"))
    cli.add_argument("--report", required=True, type=Path)
    args = cli.parse_args()
    try:
        result = summarize(args.files, args.track)
        with args.report.open("x", encoding="utf-8") as out:
            json.dump(result, out, ensure_ascii=False, indent=2, allow_nan=False)
            out.write("\n")
    except (Failure, OSError, KeyError, TypeError, ValueError) as exc:
        print("INCOMPLETE", exc, file=sys.stderr)
        return 2
    print(result["status"], result["totals"])
    return int(result["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
