"""PavoDB M1: synthetic JSONL workloads with isolated recovery probes."""

import argparse
from collections import Counter
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import queue
import random
import signal
import subprocess
import sys
import tempfile
import threading
import time

NODE = "CREATE NODE TABLE V(id INT64, PRIMARY KEY(id))"
REL = "CREATE REL TABLE E(FROM V TO V)"
INSERT = "CREATE (:V {id:$x})"
LINK = "MATCH (a:V {id:$x}),(b:V {id:$y}) CREATE (a)-[:E]->(b)"
READS = {
    "point": "MATCH (b:V {id:$x}) RETURN b.id",
    "neighbors": "MATCH (a:V {id:$x})-[:E]->(b:V) RETURN b.id",
    "twoHop": "MATCH (a:V {id:$x})-[:E*2..2]->(b:V) RETURN b.id",
}
MAX_LINE = 1024 * 1024
MAX_VISITS = 10_000


class Failure(Exception):
    def __init__(self, status, message):
        self.status = status
        super().__init__(message)


def require(condition, message):
    if not condition:
        raise Failure("fail", message)


class Runner:
    """One outstanding request. Blocking stream I/O stays off the deadline thread."""

    def __init__(self, command, cwd, deadline, timeout):
        self.deadline = deadline
        self.timeout = timeout
        self.seq = 0
        self.requests = queue.Queue()
        self.replies = queue.Queue()
        self.child = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, cwd=cwd,
        )
        self.worker = threading.Thread(target=self.pump, daemon=True)
        self.worker.start()

    def pump(self):
        try:
            with self.child.stdin as stdin, self.child.stdout as stdout:
                while (request := self.requests.get()) is not None:
                    data, sent = request
                    stdin.write(data)
                    stdin.flush()
                    if sent is not None:
                        sent.put(time.perf_counter_ns())
                    self.replies.put(stdout.readline(MAX_LINE + 1))
        except OSError:
            self.replies.put(b"")

    def kill(self):
        require(self.child.poll() is None, "process exited before kill")
        self.child.kill()
        result = self.child.wait(timeout=5)
        if os.name == "posix":
            require(result == -signal.SIGKILL, f"expected SIGKILL, exit={result}")
        else:
            require(result != 0, "expected forced termination")

    def cleanup(self, graceful=False):
        self.requests.put(None)
        try:
            if graceful:
                result = self.child.wait(timeout=min(self.timeout, 5))
                if result:
                    raise Failure("crash", f"exit={result} on EOF")
        finally:
            if self.child.poll() is None:
                self.child.kill()
            self.child.wait(timeout=5)
            self.worker.join(timeout=1)

    def send(self, op, args, sent=None):
        self.seq += 1
        remaining = min(self.timeout, self.deadline - time.monotonic())
        if remaining <= 0:
            raise Failure("timeout", "suite deadline reached")
        request = {"id": self.seq, "op": op, **args}
        self.requests.put(((json.dumps(request) + "\n").encode(), sent))
        return remaining

    def call(self, op, **args):
        remaining = self.send(op, args)
        try:
            line = self.replies.get(timeout=remaining)
        except queue.Empty:
            raise Failure("timeout", f"{op} #{self.seq} exceeded deadline") from None
        return self.decode(op, line)["rows"]

    def decode(self, op, line):
        if not line:
            raise Failure("crash", f"{op} #{self.seq} ended without reply")
        require(len(line) <= MAX_LINE and line.endswith(b"\n"), "invalid frame size")
        reply = json.loads(line)
        require(isinstance(reply, dict) and type(reply.get("id")) is int
                and reply["id"] == self.seq, "response id mismatch")
        if reply.get("ok") is False:
            stage = reply.get("stage")
            require(isinstance(stage, str) and isinstance(reply.get("error"), str),
                    "malformed error")
            raise Rejected(stage, op, reply["error"])
        require(reply.get("ok") is True and isinstance(reply.get("rows"), list)
                and isinstance(reply.get("columns"), list)
                and reply.get("more") is False, "invalid or paginated reply")
        return reply

    def query(self, query, **params):
        return self.call("execute", query=query, params=params)


class Rejected(Failure):
    def __init__(self, stage, op, message):
        self.stage = stage
        status = "unsupported" if stage == "unsupported" else "fail"
        super().__init__(status, f"{op}: {stage}: {message[:250]}")


@contextmanager
def connect(args, path, **options):
    db = Runner([args.runner], path.parent, args.deadline, args.timeout)
    graceful = False
    try:
        db.call("open", path=str(path), **options)
        yield db
        graceful = db.child.returncode is None
    except Rejected:
        graceful = db.child.returncode is None
        raise
    finally:
        db.cleanup(graceful)


def verify(rows, expected):
    require(all(isinstance(r, list) and len(r) == 1 and type(r[0]) is int
                for r in rows), "expected one signed integer per row")
    actual, wanted = Counter(r[0] for r in rows), Counter(expected)
    require(actual == wanted, f"multiplicity mismatch: expected={sum(wanted.values())}"
            f", actual={len(rows)}, missing={(wanted - actual).most_common(3)},"
            f" extra={(actual - wanted).most_common(3)}")


def verify_snapshot(db, committed):
    verify(db.query("MATCH (a:V) RETURN a.id"), [0, 1] if committed else [0])
    verify(db.query(READS["neighbors"], x=0), [1] if committed else [])
    reverse = "MATCH (a:V)<-[:E]-(b:V) RETURN b.id"
    verify(db.query(reverse, x=1), [0] if committed else [])


def recovery(args, path, case):
    with connect(args, path) as db:
        db.query(NODE)
        db.query(REL)
        db.query(INSERT, x=0)
        db.call("begin")
        db.query(INSERT, x=1)
        db.query(LINK, x=0, y=1)
        verify_snapshot(db, True)
        if case == "C28":
            db.call("cancel")
            # A no-op cancel followed by implicit rollback at close must fail.
            db.call("begin")
            verify_snapshot(db, False)
            db.call("rollback")
            db.call("close")
        elif case == "C29":
            db.call("commit")
            db.kill()
        else:
            require(case == "preCommitKill", "unknown recovery checkpoint")
            db.kill()

    started = time.perf_counter()
    with connect(args, path) as db:
        elapsed_ms = (time.perf_counter() - started) * 1000
        verify_snapshot(db, case == "C29")
        db.call("close")
    return {"reopenMs": elapsed_ms}


def unknown_file(args, path, future=False):
    # Never expose a path argument. Only a fresh file in the case's temporary dir.
    header = b"PavoDB\r\n" + (2**64 - 1).to_bytes(8, "little")
    original = (header if future else b"UNKNOWN-FORMAT!!") + bytes(range(256)) * 16
    with path.open("xb") as fixture:
        fixture.write(original)
    before = path.stat()
    try:
        with connect(args, path):
            raise Failure("fail", "unknown file accepted")
    except Rejected as exc:
        require(exc.stage == "storage", f"wrong rejection stage: {exc.stage}")
    finally:
        require(path.is_file() and not path.is_symlink(), "unknown file replaced")
        after = path.stat()
        require(before.st_ino == after.st_ino and before.st_mtime_ns == after.st_mtime_ns
                and after.st_size == len(original) and path.read_bytes() == original,
                "unknown file changed")
        require(set(path.parent.iterdir()) == {path}, "side files left after rejection")
    return {"fixtureSha256": hashlib.sha256(original).hexdigest()}


def generate(nodes, edges, seed, shape):
    """Reserve the last node for zero-result lookups and plant a self loop and multiedge."""
    graph = [[] for _ in range(nodes)]
    rng = random.Random(seed)
    digest = hashlib.sha256(f"v1 {nodes} {edges}\n".encode())
    for i in range(edges):
        if i < 3:
            src, dst = 0, int(i != 0)
        else:
            draw = rng.random()
            src = int((draw ** 3 if shape == "skew" else draw) * (nodes - 1))
            dst = int(rng.random() * (nodes - 1))
        graph[src].append(dst)
        digest.update(f"{src} {dst}\n".encode())
    return graph, digest.hexdigest()


def load(db, statement, stream, size):
    started = time.perf_counter()
    count = 0
    for parameters in stream:
        if count % size == 0:
            db.call("begin")
        db.query(statement, **parameters)
        count += 1
        if count % size == 0:
            db.call("commit")
    if count % size:
        db.call("commit")
    return count / (time.perf_counter() - started)


def summary(samples):
    ordered = sorted(samples)
    return {
        "count": len(samples), "max": ordered[-1],
        **{f"p{p}": ordered[math.ceil(len(samples) * p / 100) - 1] for p in (50, 95, 99)}
    }


def answers(graph, key, x):
    if key == "point":
        return [x]
    if key == "neighbors":
        return graph[x]
    return [dst for mid in graph[x] for dst in graph[mid]]


def benchmark(args, path, meta):
    graph, digest = generate(args.nodes, args.edges, args.seed, args.shape)
    meta.update(graphSha256=digest, maxOutDegree=max(map(len, graph)), phase="open")
    started = time.perf_counter()
    with connect(args, path) as db:
        meta["firstOpenMs"] = (time.perf_counter() - started) * 1000
        meta["phase"] = "schema"
        db.query(NODE)
        db.query(REL)
        nodes = ({"x": i} for i in range(args.nodes))
        edges = ({"x": i, "y": dst} for i, out in enumerate(graph) for dst in out)
        meta["phase"] = "insertNodes"
        meta["nodesPerSec"] = load(db, INSERT, nodes, args.batch)
        meta["phase"] = "insertEdges"
        meta["edgesPerSec"] = load(db, LINK, edges, args.batch)
        db.call("close")

    meta["phase"] = "reopen"
    with connect(args, path) as db:
        verify(db.query("MATCH (a:V) RETURN count(*)"), [args.nodes])
        verify(db.query("MATCH (a:V)-[:E]->(b:V) RETURN count(*)"), [args.edges])
        # Budget applies to the reference work, not to engine internals.
        eligible = [i for i, out in enumerate(graph)
                    if out and len(out) + sum(len(graph[v]) for v in out) <= MAX_VISITS]
        require(bool(eligible), "no nonempty roots within reference visit budget")
        rng = random.Random(args.seed)
        roots = [rng.choice(eligible) for _ in range(args.samples + args.warmup)]
        meta["eligibleRoots"] = len(eligible)
        meta["latencyMs"] = {}
        for key, query in READS.items():
            meta["phase"] = key
            samples = []
            for idx, x in enumerate(roots):
                expected = answers(graph, key, x)
                start = time.perf_counter_ns()
                rows = db.query(query, x=x)
                elapsed = (time.perf_counter_ns() - start) / 1e6
                verify(rows, expected)
                if idx >= args.warmup:
                    samples.append(elapsed)
            meta["latencyMs"][key] = summary(samples)
        verify(db.query(READS["neighbors"], x=args.nodes - 1), [])
        db.call("close")
    meta["fileBytes"] = sum(f.stat().st_size for f in path.parent.rglob("*") if f.is_file())
    meta["phase"] = "complete"


def run_case(args, case):
    started = time.monotonic()
    details = {}
    try:
        if started >= args.deadline:
            raise Failure("timeout", "suite deadline reached before start")
        with tempfile.TemporaryDirectory(prefix="pavodb-bench-") as work:
            path = Path(work).resolve() / "fixture.pavo"
            if case in ("C30", "unknownMagic"):
                # A runner unable to open any file must not pass a rejection test.
                with tempfile.TemporaryDirectory(dir=work) as control_dir:
                    with connect(args, Path(control_dir) / "control.pavo") as control:
                        control.call("close")
                details = unknown_file(args, path, future=case == "C30")
            elif case == "bench":
                benchmark(args, path, details)
            else:
                details = recovery(args, path, case)
        result = {"status": "pass"}
    except Failure as exc:
        result = {"status": exc.status, "error": str(exc)}
    except subprocess.TimeoutExpired:
        result = {"status": "timeout", "error": "worker did not terminate"}
    except (OSError, ValueError, RecursionError) as exc:
        result = {"status": "error", "error": str(exc)[:300]}
    return {**details, **result, "seconds": time.monotonic() - started}


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runner", type=Path, required=True, help="JSONL executable")
    parser.add_argument("--report", type=Path, help="write a new JSON file")
    parser.add_argument("--suite", choices=["all", "faults", "bench"], default="all")
    parser.add_argument("--smoke", action="store_true", help="use tiny defaults")
    parser.add_argument("--shape", choices=["uniform", "skew"], default="uniform")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--timeout", type=int, default=10, help="seconds per reply")
    parser.add_argument("--budget", type=int, default=120, help="seconds for all cases")
    sizes = {"nodes": (12, 100, 3, 100000), "edges": (32, 1000, 3, 1000000),
             "samples": (5, 1000, 1, 100000), "warmup": (2, 20, 0, 10000),
             "batch": (8, 100, 1, 10000)}
    for field in sizes:
        parser.add_argument("--" + field, type=int)
    args = parser.parse_args(argv)
    for field, (smoke, normal, low, high) in sizes.items():
        value = getattr(args, field)
        if value is None:
            setattr(args, field, smoke if args.smoke else normal)
        elif not low <= value <= high:
            parser.error(f"--{field} requires {low}..{high}")
    if not 1 <= args.timeout <= 600 or not 1 <= args.budget <= 86400:
        parser.error("timeout requires 1..600 and budget 1..86400")
    if args.report and (args.report.exists() or not args.report.parent.is_dir()):
        parser.error("expected a new report file under an existing directory")
    args.runner = args.runner.resolve()
    if not args.runner.is_file() or not os.access(args.runner, os.X_OK):
        parser.error("expected a runnable executable")
    return args


def fingerprint(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def main(argv=None):
    args = parse_args(argv)
    cases = [] if args.suite == "bench" else ["C28", "preCommitKill", "C29", "C30", "unknownMagic"]
    if args.suite != "faults":
        cases.append("bench")
    report = {
        "format": 1, "utc": datetime.now(timezone.utc).isoformat(),
        "runner": args.runner.name, "runnerSha256": fingerprint(args.runner),
        "system": platform.system(), "release": platform.release(),
        "machine": platform.machine(), "python": platform.python_version(),
        "settings": {k: v for k, v in vars(args).items() if k not in ("runner", "report")},
    }
    lock = Path(__file__).resolve().parents[2] / "Cargo.lock"
    if lock.is_file():
        report["workspaceLockSha256"] = fingerprint(lock)
    args.deadline = time.monotonic() + args.budget
    report["cases"] = {case: run_case(args, case) for case in cases}
    report["failed"] = sum(c["status"] != "pass" for c in report["cases"].values())
    if sys.platform.startswith("linux") or sys.platform == "darwin":
        import resource
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        report["childrenMaxRssBytes"] = rss if sys.platform == "darwin" else rss * 1024
    data = json.dumps(report, indent=2, ensure_ascii=False)
    if args.report:
        with args.report.open("x", encoding="utf-8") as out:
            print(data, file=out)
    print(data)
    return int(report["failed"] != 0)


if __name__ == "__main__":
    sys.exit(main())
