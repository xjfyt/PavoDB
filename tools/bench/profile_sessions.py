"""Measure plain, counted and separately timed K0 disk reads in limited processes."""
import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import json
from pathlib import Path
import platform
import tempfile

from bench import Failure, fingerprint, require
from disk_session import paths
from limit_worker import install
from result_json import read_object
from workload import TARGET, SUFFIX, revision, state
from workload_process import execute
from workload_report import SIZES, check_counts, exact, signature


def natural(n, name):
    require(type(n) is int and n >= 0, f"invalid {name}")
    return n


@contextmanager
def fixture(args, report, mib):
    spec = signature(args.scale, args.distribution)
    root = args.workspace.resolve(strict=True)
    source = root / "graph.pavo"
    before = state(source, spec)
    marker = root / ("workload-rebuilt.json" if args.scale == "large" else "workload-input.json")
    require(not marker.is_symlink(), "linked workload marker")
    exact(read_object(marker.read_bytes()), before, "fixture marker")
    worker = args.worker.resolve(strict=True)
    report.update(fixture=before, workerSha256=fingerprint(worker), limitBytes=mib * 2**20)
    report["limitContext"] = install(report["limitBytes"])
    try:
        with tempfile.TemporaryDirectory(dir=root, prefix="read-") as tmp:
            yield spec, worker, source, tmp
    finally:
        report["after"] = state(source, spec)
        exact(report["after"], before, "immutable fixture after run")
        exact(read_object(marker.read_bytes()), before, "fixture marker after run")
        exact(fingerprint(worker), report["workerSha256"], "worker after run")


def measured(item, command, tmp):
    metrics, raw, error = execute(command, tmp, timeout=3600)
    item.update(process=metrics, stderr=error)
    exact(metrics["exit"], 0, "worker exit")
    require(not error, "unexpected diagnostic")
    require(natural(metrics["peakRssBytes"], "peak RSS") > 0, "missing peak RSS")
    for key in ("readBytes", "writeBytes"):
        natural(metrics[key], key)
    item["payload"] = read_object(raw)
    return item["payload"]


def audit_of(payload, spec, mode):
    opening = natural(payload["openNs"], "openNs")
    a = payload["audit"]
    if mode == "plain":
        return exact(a, None, "default audit")
    for key, value in a.items():
        natural(value, key)
    n, e = spec["nodes"], spec["edges"]
    exact([a["nodes"], a["edges"], a["propertyKeys"]], [n, e, 0], "audited counts")
    require(e <= a["endpointChecks"] <= 2 * e and a["endpointChecks"] == a["endpointHits"],
            "unexpected K0 stamp coverage")
    dense = e <= 4 * 262144
    exact([a[k] for k in ("denseEdges", "packedEdges", "wideEdges", "directEdges")],
          [e, 0, 0, 0] if dense else [0, e, 0, 0], "audit path")
    require(a["nodePassNs"] + a["edgePassNs"] + a["finishNs"] <= a["auditNs"] <= opening,
            "audit time exceeds open")


def expected(spec):
    page = list(paths(spec))
    return {
        "hit": ([[2, 1000002]], None), "miss": ([], None),
        "hot": (page, None), "sparse": ([[2], [2]], None),
        "cancel": (page[:50], "cancelled"), "budget": ([], "budget"),
        "reuse": ([[spec["nodes"], 1000000 + spec["nodes"]]], None),
    }


def check_profile(name, p, mode, rows, error):
    if mode == "plain":
        return exact(p, None, "unexpected default profile")
    exact(p["complete"], error is None, "profile completion")
    count = len(rows)
    batches = 0 if name == "budget" else max(1, (count + 24) // 25)
    exact([p["rows"], p["batches"], p["matchedRows"]], [count, batches, count], name)
    steps, charged = natural(p["steps"], "steps"), natural(p["bytes"], "bytes")
    require(steps <= (1 if name == "budget" else 2000000) and charged <= 128 * 2**20,
            "budget exceeded")
    if name != "budget":
        require(steps > 0 and charged > 0, "missing debits")
        reads = [["PrimaryKeySeek", 1, 1, 1, int(name != "miss"), 0]]
        if name in ("hot", "cancel"):
            reads.extend([["AdjacencySeek", None, 1, count, count + 1, count],
                          ["AdjacencySeek", None, count, count, count * 2, count]])
        if name == "sparse":
            reads.extend([["AdjacencySeek", None, 1, 1, 2, 1],
                          ["AdjacencySeek", None, 1, 2, 3, 2]])
        cols = ("operator", "estimatedReads", "calls", "actualReads", "nodeRecords", "edgeRecords")
        ops = p["operators"]
        exact([[op[k] for k in cols] for op in ops[:len(reads)]], reads, f"{name} reads")
        require(len(ops) > len(reads) and all(op[k] is None for op in ops[len(reads):]
                                              for k in cols[2:]), "unexpected projection counters")
    timing = p["timing"]
    if mode != "timing":
        exact(timing, None, "unrequested timing")
    else:
        end = natural(timing["elapsedNs"], "elapsed")
        require(natural(timing["consumerNs"], "consumer") <= end, "consumer exceeds elapsed")
        first, last = timing["firstRowNs"], timing["lastRowNs"]
        if count:
            require(natural(first, "first") <= natural(last, "last") <= end, "invalid row timing")
        else:
            exact([first, last], [None, None], "timing for missing output")
    return {k: v for k, v in p.items() if k != "timing"}


def validate(payload, spec, mode, samples):
    exact(payload["format"], 1, "worker format")
    exact(payload["mode"], mode, "worker mode")
    exact(payload["input"], spec, "input dimensions")
    audit_of(payload, spec, mode)
    counts = check_counts("profile", payload["timings"], samples)
    exact(counts["notSuccessful"] + counts["warmupFailures"], 0, "failed measurements")
    cases = expected(spec)
    exact(sorted(payload["results"]), sorted(cases), "result population")
    costs = {}
    for name, (rows, error) in cases.items():
        result = payload["results"][name]
        exact([result["rows"], result["error"]], [rows, error], name)
        costs[name] = check_profile(name, result["profile"], mode, rows, error)
    return costs


def summarize(values):
    ordered = sorted(values)
    size = len(values)
    require(size > 0, "no samples")
    return {"n": size, "p50": ordered[(size - 1) // 2],
            "p95": ordered[(95 * size - 1) // 100], "max": ordered[-1]}


def schedule(pairs):
    for i in range(pairs):
        yield from (("counts", "plain") if i % 2 else ("plain", "counts"))
    # One independent diagnostic run. Never include its row clocks in the A/B series.
    yield "timing"


def summary(runs):
    result = {}
    for mode in ("plain", "counts"):
        group = [r for r in runs if r["mode"] == mode]
        result[mode] = {
            "openNs": summarize([r["payload"]["openNs"] for r in group]),
            "peakRssBytes": summarize([r["process"]["peakRssBytes"] for r in group]),
            "queryNs": {k: summarize([
                ns for r in group
                for ns in r["payload"]["timings"]["measurements"][k]["latencyNs"]["raw"]
            ]) for k in group[0]["payload"]["results"]},
        }
    result["reviewOver5Percent"] = [
        k for k, latency in result["plain"]["queryNs"].items()
        if result["counts"]["queryNs"][k]["p50"] * 100 > latency["p50"] * 105
    ]
    return result


def run(args, report):
    plan = list(schedule(args.pairs))
    require(1 <= args.samples <= 1000, "expected 1..1000 samples")
    report.update(plan=plan, samples=args.samples, runs=[], remaining=len(plan))
    reference = None
    with fixture(args, report, 128) as (spec, worker, source, tmp):
        for i, mode in enumerate(plan):
            item = {"mode": mode, "position": i + 1}
            report["runs"].append(item)
            data = measured(item, [worker, source, args.scale, args.distribution,
                                   mode, args.samples], tmp)
            costs = validate(data, spec, mode, args.samples)
            if mode != "plain":
                if reference is None:
                    reference = costs
                exact(costs, reference, "counter stability")
            report["remaining"] -= 1
    report["summary"] = summary(report["runs"])


def driver(description, source, binary, run_workload):
    p = argparse.ArgumentParser(description=description)
    p.add_argument("--worker", type=Path, default=TARGET / "examples" / (binary + SUFFIX))
    p.add_argument("--workspace", type=Path, required=True)
    p.add_argument("--scale", choices=SIZES, required=True)
    p.add_argument("--distribution", choices=("uniform", "long-tail"), required=True)
    p.add_argument("--report", type=Path, required=True)
    p.add_argument("--revision", help="source identity for an archive without Git metadata")
    if binary == "profile_sessions":
        p.add_argument("--samples", type=int, default=100)
        p.add_argument("--pairs", type=int, choices=range(1, 13), default=6)
    args = p.parse_args()
    report = dict(status="FAIL", revision=args.revision or revision(),
                  utc=datetime.now(timezone.utc).isoformat(), os=platform.system(),
                  arch=platform.machine(), driverSha256=fingerprint(Path(source)))
    with args.report.open("x", encoding="utf-8") as output:
        try:
            run_workload(args, report)
            report["status"] = "PASS"
        except (Failure, OSError, ValueError, TypeError, RuntimeError, KeyError, IndexError) as exc:
            report["error"] = str(exc)
        finally:
            json.dump(report, output, indent=2, ensure_ascii=False, allow_nan=False)
    print(report["status"], report.get("error", ""))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(driver(__doc__, __file__, "profile_sessions", run))
