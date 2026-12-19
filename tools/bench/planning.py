"""Interleaved query-plan measurements on two isolated synthetic v2 graphs."""
import argparse
from collections import defaultdict
from contextlib import ExitStack
import json
from pathlib import Path
import statistics
import tempfile
import time
from types import SimpleNamespace

from bench import connect, fingerprint, require, verify
from engine import fixture, load

COUNT = "MATCH (v:V) WHERE v.score >= $k RETURN count(*)"
PAGE = ("MATCH (v:V) WHERE v.score >= $k RETURN v.id "
        "ORDER BY v.score DESC, v.id LIMIT 20")
REVERSE = "MATCH (s:V)-[:E]->(t:V {id:$x}) RETURN s.id"


def queries(data, i):
    threshold = 10 + i % 21
    selected = [x for x, score in enumerate(data.scores) if score >= threshold]
    yield "filteredCount", COUNT, {"k": threshold}, [len(selected)], False
    page = sorted(selected, key=lambda x: (-data.scores[x], x))[:20]
    yield "filteredTop20", PAGE, {"k": threshold}, page, True
    end = data.roots[i]
    yield "endpointSeek", REVERSE, {"x": end}, [a for a, b in data.edges if b == end], False


def compare(old, new):
    args = SimpleNamespace(nodes=2000, edges=10000, seed=42, lookups=40)
    data = fixture(args)
    report = {"settings": vars(args), "graphSha256": data.digest}
    with tempfile.TemporaryDirectory() as temp, ExitStack() as stack:
        roles = []
        times = defaultdict(list)
        for name, path in [("baseline", old), ("candidate", new)]:
            options = SimpleNamespace(runner=str(path.resolve()), deadline=time.monotonic() + 180,
                                      timeout=30)
            db = stack.enter_context(connect(options, Path(temp) / (name + ".pavo")))
            load(db, data, {})
            report[name] = {"sha256": fingerprint(path)}
            roles.append((name, db))
        for i in range(args.lookups + 1):
            for metric, query, params, expected, ordered in queries(data, i):
                for role, db in roles:
                    start = time.perf_counter_ns()
                    rows = db.query(query, **params)
                    elapsed = (time.perf_counter_ns() - start) / 1e6
                    verify(rows, expected)
                    if ordered:
                        require(rows == [[x] for x in expected], "page order mismatch")
                    if i:
                        times[role, metric].append(elapsed)
            roles.reverse()
        for (role, metric), values in times.items():
            report[role][metric] = {"medianMs": statistics.median(values), "samplesMs": values}
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True, type=Path)
    parser.add_argument("--runner", required=True, type=Path)
    options = parser.parse_args()
    print(json.dumps(compare(options.baseline, options.runner), indent=2))
