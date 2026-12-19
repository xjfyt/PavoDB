"""Behavior and latency probes for wide Top-K, long WALK and entity updates."""
import argparse
import json
from pathlib import Path
import statistics
import tempfile
import time
from types import SimpleNamespace

from bench import READS, REL, Rejected, connect, fingerprint, require, verify
from engine import fixture, load


def check(db, name, query, expected, samples, baseline):
    try:
        require(db.query(query) == expected, f"unexpected {name} warmup result")
        times = []
        for _ in range(samples):
            start = time.perf_counter_ns()
            rows = db.query(query)
            times.append((time.perf_counter_ns() - start) / 1e6)
            require(rows == expected, f"unexpected {name} result")
        return {"status": "pass", "medianMs": statistics.median(times), "samplesMs": times}
    except Rejected as exc:
        if not baseline:
            raise
        return {"status": "rejected", "stage": exc.stage}


def run(runner, baseline):
    args = SimpleNamespace(runner=str(runner.resolve()), deadline=time.monotonic() + 120, timeout=30)
    results = {"sha256": fingerprint(runner)}
    with tempfile.TemporaryDirectory() as temp, connect(args, Path(temp) / "test.pavo") as db:
        db.call("begin")
        db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY, body STRING)")
        db.query(REL)
        body = "a" * 16384
        db.query("UNWIND $ids AS i CREATE (:V {id:i,body:$body})", ids=list(range(127)), body=body)
        db.query("CREATE (:V {id:127,body:$body})", body=body + "z")
        db.query("MATCH (v:V {id:0}) CREATE (v)-[:E]->(v)")
        db.call("commit")
        cases = [
            ("wide", "MATCH (n:V) RETURN n.body ORDER BY n.id DESC LIMIT 1", [[body + "z"]], 31),
            ("walk", "MATCH (n:V {id:0})-[:E*8192]->(m) RETURN m.id", [[0]], 7),
            ("entity", "MATCH (a:V {id:0}) WITH collect(a) AS xs UNWIND xs AS x "
             "MATCH (x)-[:E]->(y) RETURN y.id", [[0]], 1),
            ("patch", "MERGE (v:V {id:128}) ON CREATE SET v={body:'ok'} "
             "ON MATCH SET v += {body:'ok'} RETURN v.body", [["ok"]], 1),
        ]
        for name, query, expected, samples in cases:
            results[name] = check(db, name, query, expected, samples, baseline)
    return results


def paired_neighbors(baseline, candidate):
    """Measure the same root in adjacent calls, swapping order for each pair."""
    data = fixture(SimpleNamespace(nodes=2000, edges=10000, seed=42, lookups=4000))
    deadline = time.monotonic() + 120

    def options(path):
        return SimpleNamespace(runner=str(path.resolve()), deadline=deadline, timeout=30)

    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        with connect(options(baseline), root / "before.pavo") as old, \
                connect(options(candidate), root / "after.pavo") as new:
            for db in [old, new]:
                load(db, data, {})
            elapsed = {"baseline": [], "candidate": []}
            roles = [("baseline", old), ("candidate", new)]
            for i, x in enumerate(data.roots):
                for role, db in roles:
                    start = time.perf_counter_ns()
                    rows = db.query(READS["neighbors"], x=x)
                    duration = (time.perf_counter_ns() - start) / 1e6
                    verify(rows, data.graph[x])
                    if i:
                        elapsed[role].append(duration)
                roles.reverse()
            return {role: {"pairs": len(times), "medianMs": statistics.median(times)}
                    for role, times in elapsed.items()}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--paired", action="store_true", help="also interleave one-hop calls")
    opts = parser.parse_args()
    result = {"baseline": run(opts.baseline, True), "candidate": run(opts.runner, False)}
    if opts.paired:
        result["neighbors"] = paired_neighbors(opts.baseline, opts.runner)
    print(json.dumps(result, indent=2))
