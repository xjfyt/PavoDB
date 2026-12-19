"""Interrupt PavoDB around commit and check whole snapshots in fresh processes."""

import argparse
from collections import Counter
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import queue
import subprocess
import sys
import tempfile
import time

from bench import Failure, MAX_LINE, connect, fingerprint, require


def stage(db, n):
    db.call("begin")
    db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY, rev INT64)")
    db.query("CREATE REL TABLE E(FROM V TO V, mark INT64)")
    db.query("CREATE (a:V {id:0, rev:0}), (b:V {id:$old, rev:0}), "
             "(a)-[:E {mark:0}]->(b), (a)-[:E {mark:0}]->(a)", old=-1)
    db.call("commit")
    verify(db, n, "old")
    db.call("begin")
    db.query("MATCH (b:V {id:$old}) DETACH DELETE b", old=-1)
    db.query("MATCH (a:V {id:0}) SET a.rev=1")
    db.query("UNWIND $ids AS i CREATE (:V {id:i, rev:i})", ids=list(range(1, n + 1)))
    db.query("UNWIND $links AS l MATCH (a:V {id:l.a}), (b:V {id:l.b}) "
             "CREATE (a)-[:E {mark:l.b}]->(b)",
             links=[{"a": i - 1, "b": i} for i in range(1, n + 1)])
    verify(db, n, "new")


def model(n, state, appended):
    # Include a self-loop in both snapshots; replacing all old edges is incorrect.
    edges = [(0, 0, 0)]
    if state == "new":
        nodes = [(0, 1)] + [(i, i) for i in range(1, n + 1)]
        edges.extend((i - 1, i, i) for i in range(1, n + 1))
    else:
        nodes = [(0, 0), (-1, 0)]
        edges.append((0, 0, -1))
    if appended:
        nodes.append((n + 1, 7))
        edges.append((0, 7, n + 1))
    return Counter(nodes), Counter(edges)


def integers(rows, width):
    require(all(isinstance(r, list) and len(r) == width and all(type(v) is int for v in r)
                for r in rows), "expected integer keys and attributes")
    return Counter(map(tuple, rows))


def verify(db, n, expected=None, appended=False):
    nodes = integers(db.query("MATCH (v:V) RETURN v.id, v.rev"), 2)
    # Classify first, then require the entire graph to match the same revision.
    state = "new" if (0, 1) in nodes else "old"
    require(expected is None or expected == state, f"expected {expected}, got {state}")
    wanted, edges = model(n, state, appended)
    require(nodes == wanted, "torn node set or changed properties")
    by_id = db.query("UNWIND $keys AS k MATCH (v:V {id:k}) RETURN k, v.id, v.rev",
                     keys=list(range(-1, n + 2)))
    require(integers(by_id, 3) == Counter((key, key, rev) for key, rev in wanted.elements()),
            "primary key lookup mismatch")
    for direction, path in (("out", "(a:V)-[e:E]->(b:V)"), ("in", "(b:V)<-[e:E]-(a:V)")):
        result = db.query(f"MATCH {path} RETURN a.id, e.mark, b.id")
        require(integers(result, 3) == edges, f"{direction} adjacency/property mismatch")
    return state


def reply_status(db, line):
    # A complete reply may already be buffered in the pipe when the child dies.
    require(len(line) <= MAX_LINE, "oversized commit response")
    if not line:
        return "missing"
    if not line.endswith(b"\n"):
        return "partial"
    response = db.decode("commit", line)
    require(response.get("inTransaction") is False and not response["rows"]
            and not response["columns"], "invalid commit response")
    return "ack"


def receive(q, deadline):
    try:
        return q.get(timeout=max(0, deadline - time.monotonic()))
    except queue.Empty:
        raise Failure("timeout", "commit probe deadline reached") from None


def interrupt(db, delay_ms, details):
    if delay_ms == "before":
        db.kill()
        return "notSent"
    if delay_ms == "ack":
        db.call("commit")
        db.kill()
        return "ack"

    sent = queue.Queue()
    deadline = min(db.deadline, time.monotonic() + db.timeout)
    db.send("commit", {}, sent)
    # Python 3.11 on Windows can give monotonic() a coarser tick than
    # the 1 ms fault window. Keep the suite deadline on its own clock.
    flushed_ns = receive(sent, deadline)
    due_ns = flushed_ns + delay_ms * 1_000_000
    while True:
        now_ns = time.perf_counter_ns()
        remaining = (due_ns - now_ns) / 1_000_000_000
        budget = deadline - time.monotonic()
        if budget <= 0:
            raise Failure("timeout", "missed kill deadline")
        if remaining <= 0:
            break
        if remaining >= budget:
            raise Failure("timeout", "delay exceeds remaining time")
        time.sleep(remaining)
    details["flushToKillRequestMs"] = round((now_ns - flushed_ns) / 1_000_000, 3)
    db.kill()
    return reply_status(db, receive(db.replies, deadline))


def probe(args, delay, path, details):
    details["phase"] = "stage"
    with connect(args, path) as db:
        stage(db, args.nodes)
        details["phase"] = "kill"
        details["reply"] = interrupt(db, delay, details)

    details["phase"] = "recover"
    required = {"ack": "new", "notSent": "old", "missing": None, "partial": None}
    with connect(args, path, existing=True) as db:
        state = verify(db, args.nodes, required[details["reply"]])
        details.update(recovered=state, phase="append")
        db.call("begin")
        db.query("MATCH (a:V {id:0}) CREATE (a)-[:E {mark:7}]->(:V {id:$key, rev:7})",
                 key=args.nodes + 1)
        db.call("commit")
        db.call("close")
    details["phase"] = "reopen"
    with connect(args, path, existing=True, readOnly=True) as db:
        verify(db, args.nodes, state, appended=True)
        db.call("close")
    details["phase"] = "complete"


def run_case(args, delay, round_number):
    start = time.monotonic()
    case = {"round": round_number, "trigger": delay}
    try:
        if start >= args.deadline:
            raise Failure("timeout", "suite deadline reached")
        with tempfile.TemporaryDirectory(prefix="pavodb-commit-") as tmp:
            probe(args, delay, Path(tmp).resolve() / "crash.pavo", case)
        case["status"] = "pass"
    except Failure as exc:
        case.update(status=exc.status, error=str(exc))
    except subprocess.TimeoutExpired:
        case.update(status="timeout", error="worker did not terminate")
    except (OSError, RecursionError, ValueError) as exc:
        case.update(status="error", error=str(exc)[:300])
    return {**case, "seconds": time.monotonic() - start}


def summarize(cases):
    failed = sum(c["status"] != "pass" for c in cases)
    unconfirmed = Counter(c["recovered"] for c in cases
                          if c["status"] == "pass" and c["reply"] in ("missing", "partial"))
    status = "fail" if failed else "pass" if unconfirmed else "inconclusive"
    return {"status": status, "failed": failed, "unconfirmed": dict(unconfirmed)}


def parse_args(argv):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--runner", type=Path, required=True)
    p.add_argument("--report", type=Path)
    p.add_argument("--nodes", type=int, default=1024)
    p.add_argument("--rounds", type=int, default=1)
    p.add_argument("--delays-ms", nargs="+", type=int, default=[0, 1, 5, 20, 80])
    p.add_argument("--timeout", type=int, default=15)
    p.add_argument("--budget", type=int, default=120)
    args = p.parse_args(argv)
    args.runner = args.runner.resolve()
    if not args.runner.is_file() or not os.access(args.runner, os.X_OK):
        p.error("expected an executable runner")
    if args.report and (args.report.exists() or not args.report.parent.is_dir()):
        p.error("expected a new report under an existing directory")
    if not 16 <= args.nodes <= 4096 or not 1 <= args.rounds <= 12:
        p.error("nodes require 16..4096, rounds require 1..12")
    if len(args.delays_ms) > 16 or not all(0 <= d <= 1000 for d in args.delays_ms):
        p.error("provide at most 16 delays of 0..1000 ms")
    if not 2 <= args.timeout <= 120 or not 1 <= args.budget <= 3600:
        p.error("timeout requires 2..120, budget requires 1..3600 seconds")
    return args


def main(argv=None):
    args = parse_args(argv)
    report = {"format": 1, "utc": datetime.now(timezone.utc).isoformat(),
              "system": platform.system(), "machine": platform.machine(),
              "runnerSha256": fingerprint(args.runner),
              "settings": {k: v for k, v in vars(args).items() if k not in ("runner", "report")}}
    args.deadline = time.monotonic() + args.budget
    cases = [run_case(args, delay, r) for r in range(1, args.rounds + 1)
             for delay in ("before", *args.delays_ms, "ack")]
    report.update(summarize(cases), cases=cases)
    data = json.dumps(report, ensure_ascii=False, indent=2)
    if args.report:
        with args.report.open("x", encoding="utf-8") as out:
            print(data, file=out)
    print(data)
    return int(report["status"] != "pass")


if __name__ == "__main__":
    sys.exit(main())
