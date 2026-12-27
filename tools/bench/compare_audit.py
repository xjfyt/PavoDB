"""Compare sparse_audit executables on one freshly prepared synthetic graph."""
import argparse
from datetime import datetime, timezone
from fractions import Fraction
import json
from pathlib import Path
import platform
import re
import statistics
import sys
import tempfile

from bench import Failure, fingerprint, require
from compare_sessions import SIDES, schedule
from profile_sessions import measured, natural
from workload_report import exact

SHAPES = ("singleton", "permuted", "rare", "spaced", "offset", "wide", "wide-singleton", "wide-spaced")
BASES = (128, 262144, 524288)
CLOCKS = ("open", "audit", "nodePass", "edgePass", "finish")


def paths(shape, base):
    n = base + 5
    if n < 262144:
        packed, direct = 0, n
    elif shape in ("wide-singleton", "wide-spaced"):
        packed, direct = 0, 0
    elif shape in ("offset", "wide"):
        packed, direct = base // 4, 0
    else:
        packed, direct = n, 0
    return dict(dense=0, direct=direct, packed=packed, wide=n - packed - direct,
                endpointChecks=2 * n, endpointHits=base // 2 - 1 if shape == "wide" else 2 * n)


def validate(payload, shape, base, mode, reference=None):
    n = base + 5
    if mode == "prepare":
        usage = payload["usage"]
        require(isinstance(usage, list) and len(usage) == 2
                and natural(usage[1], "charged bytes") > 0, "invalid budget")
        require(natural(payload["logicalBytes"], "logical bytes") > 0, "empty graph")
        exact(payload, dict(format=1, shape=shape, base=base, mode=mode, nodes=n, edges=n,
                            logicalBytes=payload["logicalBytes"], usage=[4 * n, usage[1]]),
              "prepared graph")
        return
    require(mode == "sample" and reference is not None, "missing prepared graph")
    ns = payload["ns"]
    times = {key: natural(ns[key], key) for key in CLOCKS}
    # The incomplete batch can do most of its index work during finish.
    edges = times["edgePass"] + times["finish"]
    require(times["open"] > 0 and times["nodePass"] > 0 and edges > 0
            and times["nodePass"] + edges <= times["audit"], "invalid audit intervals")
    exact(payload, dict(reference, mode=mode, paths=paths(shape, base), ns=times),
          "fixture, budget or audit path")


def order(pairs, candidate_first):
    # Keep the ratio oriented candidate / baseline even if the first child changes.
    for pair, side in schedule(pairs):
        if candidate_first:
            side = "candidate" if side == "baseline" else "baseline"
        yield pair, side


def summarize(runs, pairs, candidate_first):
    exact([(r["pair"], r["side"]) for r in runs], list(order(pairs, candidate_first)),
          "alternating pairs")
    by_side = {side: [r["payload"]["ns"] for r in runs if r["side"] == side]
               for side in SIDES}

    def times(side, name):
        return [ns["edgePass"] + ns["finish"] if name == "edgeAndFinish" else ns[name]
                for ns in by_side[side]]

    result = {}
    for name in ("open", "audit", "nodePass", "edgeAndFinish"):
        left, right = (times(side, name) for side in SIDES)
        ratios = [Fraction(b, a) for a, b in zip(left, right)]
        result[name] = dict(baselineMedianNs=statistics.median(left),
                            candidateMedianNs=statistics.median(right),
                            pairedRatio=float(statistics.median(ratios)),
                            fasterPairs=sum(value < 1 for value in ratios))
    return result


def run(args, report):
    workers = {side: getattr(args, side).resolve(strict=True) for side in SIDES}
    builds = {}
    for side, worker in workers.items():
        rev = getattr(args, side + "_revision")
        require(re.fullmatch("[a-f0-9]{40}", rev), "supply full source commits")
        builds[side] = dict(revision=rev, sha256=fingerprint(worker))
    report.update(builds=builds, shape=args.shape, base=args.base, pairs=args.pairs,
                  candidateFirst=args.candidate_first, prepare={}, runs=[])
    with tempfile.TemporaryDirectory(prefix="sparse-") as tmp:
        db = Path(tmp) / "graph.pavo"

        def worker(item, side, mode):
            exe = workers[side]
            expected = builds[side]["sha256"]
            exact(fingerprint(exe), expected, "worker before " + mode)
            data = measured(item, [exe, mode, args.shape, args.base, db], tmp)
            exact(fingerprint(exe), expected, "worker after " + mode)
            require(db.is_file() and not db.is_symlink(), "expected a regular fixture")
            return data

        ref = worker(report["prepare"], "candidate", "prepare")
        validate(ref, args.shape, args.base, "prepare")
        report.update(fileBytes=db.stat().st_size, fileSha256=fingerprint(db))
        require(report["fileBytes"] > 0, "empty fixture")
        for pair, side in order(args.pairs, args.candidate_first):
            item = dict(pair=pair, side=side)
            report["runs"].append(item)
            data = worker(item, side, "sample")
            item["fileSha256"] = fingerprint(db)
            exact(item["fileSha256"], report["fileSha256"], "read-only fixture")
            validate(data, args.shape, args.base, "sample", ref)
        report["summary"] = summarize(report["runs"], args.pairs, args.candidate_first)


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    for side in SIDES:
        p.add_argument("--" + side, type=Path, required=True)
        p.add_argument("--" + side + "-revision", required=True)
    p.add_argument("--shape", choices=SHAPES, required=True)
    p.add_argument("--base", type=int, choices=BASES, required=True)
    p.add_argument("--pairs", type=int, choices=range(2, 33, 2), default=6)
    p.add_argument("--candidate-first", action="store_true")
    p.add_argument("--report", type=Path, required=True)
    args = p.parse_args(argv)
    report = dict(format=1, status="FAIL", utc=datetime.now(timezone.utc).isoformat(),
                  os=platform.system(), arch=platform.machine(),
                  driverSha256=fingerprint(Path(__file__)))
    try:
        with args.report.open("x", encoding="utf-8") as output:
            try:
                run(args, report)
                report["status"] = "PASS"
            except (Failure, OSError, ValueError, KeyError, TypeError, RuntimeError) as exc:
                report["error"] = str(exc)
            json.dump(report, output, indent=2, ensure_ascii=False, allow_nan=False)
            output.write("\n")
    except OSError as exc:
        print("cannot write report:", exc, file=sys.stderr)
        return 1
    print(report["status"], report.get("error", report.get("summary")))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
