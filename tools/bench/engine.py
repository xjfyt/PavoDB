"""Compare JSONL runners on identical synthetic graphs. See --help for bounds.

All reported latencies include synchronous JSONL round trips and decoding.
The baseline and candidate each use their own temporary file and processes.
No application data is read. Every measured run must pass independent checks.
"""

import argparse
from collections import Counter
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import random
import subprocess
import tempfile
import time
from types import SimpleNamespace

from bench import READS, REL, Failure, answers, connect, fingerprint, generate, require, summary, verify

CREATE = "CREATE NODE TABLE V(id INT64 PRIMARY KEY, score INT64)"
NODES = "UNWIND $data AS d CREATE (:V {id:d.i, score:d.s})"
EDGES = ("UNWIND $data AS d MATCH (a:V {id:d.src}), (b:V {id:d.dst}) "
         "CREATE (a)-[:E]->(b)")
TOP = "MATCH (v:V) RETURN v.id, v.score ORDER BY v.score DESC, v.id ASC LIMIT 20"
SCAN = "MATCH (v:V) RETURN v.id, v.score"
LINKS = "MATCH (a:V)-[:E]->(b:V) RETURN a.id, b.id"
UPDATE = "MATCH (v:V {id:$key}) SET v.score=$score"
BATCH = 512


def pairs(rows, expected, ordered=False):
    require(all(isinstance(row, list) and len(row) == 2
                and all(type(value) is int for value in row) for row in rows),
            "expected pairs of integers")
    actual = map(tuple, rows)
    if ordered:
        require(list(actual) == list(expected), "ordered top-k mismatch")
    else:
        require(Counter(actual) == Counter(expected), "snapshot multiset mismatch")


def fixture(args):
    graph, digest = generate(args.nodes, args.edges, args.seed, "uniform")
    rng = random.Random(args.seed)
    # Use a small domain to ensure ties, broken explicitly by business key.
    scores = [rng.randrange(31) for _ in graph]
    roots = [rng.randrange(len(graph) - 1) for _ in range(args.lookups + 1)]
    return SimpleNamespace(graph=graph, digest=digest, scores=scores, roots=roots,
                           edges=[(i, j) for i, out in enumerate(graph) for j in out],
                           top=sorted(enumerate(scores), key=lambda x: (-x[1], x[0]))[:20])


def elapsed(start):
    return (time.perf_counter_ns() - start) / 1e6


def load(db, data, times):
    nodes = [{"i": i, "s": score} for i, score in enumerate(data.scores)]
    edges = [{"src": src, "dst": dst} for src, dst in data.edges]
    db.call("begin")
    db.query(CREATE)
    db.query(REL)
    db.call("commit")
    start = time.perf_counter_ns()
    db.call("begin")
    for query, records in [(NODES, nodes), (EDGES, edges)]:
        for i in range(0, len(records), BATCH):
            db.query(query, data=records[i:i + BATCH])
    commit = time.perf_counter_ns()
    db.call("commit")
    times["bulkCommit"] = [elapsed(commit)]
    times["bulkLoad"] = [elapsed(start)]


def read_cases(data, args):
    for name, query in READS.items():
        yield name, query, [({"x": x}, answers(data.graph, name, x))
                            for x in data.roots], verify
    for name, query, expected, check in [
        ("scan", SCAN, list(enumerate(data.scores)), pairs),
        ("countNodes", "MATCH (v:V) RETURN count(*)", [len(data.graph)], verify),
        ("countEdges", "MATCH (a:V)-[:E]->(b:V) RETURN count(*)", [len(data.edges)], verify),
        ("top20", TOP, data.top, lambda rows, target: pairs(rows, target, ordered=True)),
    ]:
        yield name, query, [({}, expected)] * (args.samples + 1), check


def update(db, data, scores, times, count):
    times["updateTxn"], times["updateCommit"] = [], []
    for i in range(count + 1):
        key = data.roots[i % len(data.roots)]
        value = -1 - i
        start = time.perf_counter_ns()
        db.call("begin")
        db.query(UPDATE, key=key, score=value)
        commit = time.perf_counter_ns()
        db.call("commit")
        end = time.perf_counter_ns()
        if i:
            times["updateTxn"].append((end - start) / 1e6)
            times["updateCommit"].append((end - commit) / 1e6)
        verify(db.query("MATCH (v:V {id:$key}) RETURN v.score", key=key), [value])
        scores[key] = value


def exercise(args, path, data, report, times):
    report["phase"] = "load"
    with connect(args, path) as db:
        load(db, data, times)
        db.call("close")
    scores = data.scores.copy()
    report["phase"] = "reopen"
    start = time.perf_counter_ns()
    with connect(args, path, existing=True) as db:
        times["reopen"] = [elapsed(start)]
        pairs(db.query(LINKS), data.edges)
        verify(db.query(READS["neighbors"], x=0), data.graph[0])
        verify(db.query(READS["neighbors"], x=len(data.graph) - 1), [])
        for name, query, cases, check in read_cases(data, args):
            report["phase"] = name
            times[name] = []
            for i, (params, expected) in enumerate(cases):
                start = time.perf_counter_ns()
                rows = db.query(query, **params)
                ms = elapsed(start)
                check(rows, expected)
                if i:
                    times[name].append(ms)
        report["phase"] = "update"
        update(db, data, scores, times, args.samples)
        db.call("close")
    report["phase"] = "durability"
    with connect(args, path, existing=True, readOnly=True) as db:
        pairs(db.query(SCAN), enumerate(scores))
        pairs(db.query(LINKS), data.edges)
        db.call("close")
    report.update(fileBytes=path.stat().st_size, phase="complete", status="pass")


def compare(args):
    started = time.monotonic()
    data = fixture(args)
    roles = {"candidate": args.runner}
    if args.baseline:
        roles = {"baseline": args.baseline, **roles}
    report = {
        "format": 1, "utc": datetime.now(timezone.utc).isoformat(),
        "system": platform.system(), "release": platform.release(),
        "machine": platform.machine(), "python": platform.python_version(),
        "runnerSha256": {key: fingerprint(path) for key, path in roles.items()},
        "settings": {key: value for key, value in vars(args).items()
                     if key not in ("runner", "baseline", "report")},
        "graphSha256": data.digest, "batch": BATCH, "warmupsPerQuery": 1,
        "runs": [],
    }
    totals = {role: {} for role in roles}
    for r in range(args.rounds):
        for role in list(roles)[::(-1 if r % 2 else 1)]:
            opts = SimpleNamespace(runner=roles[role], timeout=args.timeout,
                                   deadline=started + args.budget, samples=args.samples)
            row = {"role": role, "round": r + 1, "phase": "setup"}
            report["runs"].append(row)
            times = {}
            try:
                if time.monotonic() >= opts.deadline:
                    raise Failure("timeout", "suite deadline reached")
                with tempfile.TemporaryDirectory(prefix="pavo-engine-") as tmp:
                    exercise(opts, Path(tmp).resolve() / "test.pavo", data, row, times)
            except Failure as exc:
                row.update(status=exc.status, error=str(exc)[:500])
            except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
                row.update(status="error", error=str(exc)[:500])
            if row.get("status") == "pass":
                row["ms"] = {key: summary(values) for key, values in times.items()}
                for key, values in times.items():
                    totals[role].setdefault(key, []).extend(values)
    passed = all(r["status"] == "pass" for r in report["runs"])
    report.update(status="pass" if passed else "fail", seconds=time.monotonic() - started)
    if passed:
        report["ms"] = {role: {key: summary(values) for key, values in samples.items()}
                        for role, samples in totals.items()}
        if args.baseline:
            old, new = report["ms"]["baseline"], report["ms"]["candidate"]
            report["baselineOverCandidateP50"] = {
                k: old[k]["p50"] / new[k]["p50"] if new[k]["p50"] > 0 else None
                for k in old
            }
    return report


def parse_args(argv):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--runner", required=True, type=Path, help="candidate JSONL executable")
    p.add_argument("--baseline", type=Path, help="optional old executable, same protocol")
    p.add_argument("--report", type=Path, help="new output file")
    p.add_argument("--seed", type=int, default=42)
    bounds = {"nodes": (2000, 128, 8192), "edges": (10000, 3, 16000),
              "rounds": (1, 1, 8), "samples": (5, 1, 50), "lookups": (50, 1, 1000),
              "timeout": (30, 1, 300), "budget": (180, 1, 3600)}
    for name, (default, low, high) in bounds.items():
        p.add_argument("--" + name, default=default, type=int,
                       help=f"{low}..{high}, default {default}")
    args = p.parse_args(argv)
    for name, (_, low, high) in bounds.items():
        if not low <= getattr(args, name) <= high:
            p.error(f"--{name} requires {low}..{high}")
    if args.edges > 12 * args.nodes:
        p.error("average out-degree cannot exceed 12")
    for name in ("runner", "baseline"):
        path = getattr(args, name)
        if path is not None:
            if not path.is_file() or not os.access(path, os.X_OK):
                p.error(f"--{name} requires an executable")
            setattr(args, name, path.resolve())
    if args.report and (args.report.exists() or not args.report.parent.is_dir()):
        p.error("expected a new file under an existing directory")
    return args


def main(argv=None):
    args = parse_args(argv)
    report = compare(args)
    payload = json.dumps(report, indent=2, allow_nan=False)
    if args.report:
        with args.report.open("x", encoding="utf-8") as out:
            print(payload, file=out)
    print(payload)
    return int(report["status"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
