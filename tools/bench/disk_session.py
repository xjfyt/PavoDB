"""Replay P1 over a private clone of a checked K0 fixture in one 128 MiB process."""
import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import io
import json
import math
from pathlib import Path
import platform
import shutil
import tempfile

from bench import Failure, fingerprint, require
from limit_worker import install
from result_json import read_object
from workload import TARGET, SUFFIX, revision, state
from workload_process import execute
from workload_report import P1_FRAME_BYTES, SIZES, check_session_terminal, exact, signature

POINT = "MATCH (v:V {id:$id}) RETURN v.id AS id, v.score AS score"
TWO = "MATCH (:V {id:1})-[:E]->(:V)-[:E]->(v:V) RETURN v.id AS id LIMIT 100"


def paths(spec):
    """Independent expected destination of each path, including the parallel edge."""
    n = spec["nodes"] - 102
    mask = (1 << 64) - 1
    for i in range(1, 101):
        lane = 2 * (spec["hubOutDegree"] + max(2, i) - 1) + 1
        z = (42 + lane * 0x9e3779b97f4a7c15) & mask
        z = ((z ^ (z >> 30)) * 0xbf58476d1ce4e5b9) & mask
        z = ((z ^ (z >> 27)) * 0x94d049bb133111eb) & mask
        rank = (z ^ (z >> 31)) % n
        yield [102 + (rank * rank // n if spec["distribution"] == "long-tail" else rank)]


def requests(spec):
    # Each planned operation consists of one request, zero or more expected
    # batches and a terminal frame. ACKs are not separate operations.
    def point(key, revision, pinned=False):
        value = 1_000_000 + key + (revision if key in (1, 2) else 0)
        return (dict(op="query", query=POINT, params={"id": key}, pinned=pinned),
                [dict(type="batch", columns=["id", "score"], rows=[[key, value]])],
                dict(type="done", revision=revision))

    def info(revision):
        return (dict(op="info"), [], dict(type="done", audits=1, hasIndexes=True,
                nodes=spec["nodes"], edges=spec["edges"], writable=True,
                revision=revision, pinnedRevision=None))

    yield "info", info(0)
    yield "pin", (dict(op="pin"), [], dict(type="done", revision=0))
    page = list(paths(spec))
    batches = [dict(type="batch", columns=["id"], rows=page[n:n+25]) for n in range(0, 100, 25)]
    for rev in range(100):
        for n in range(10):
            key = ((rev * 10 + n) * 7919 + 42) % spec["nodes"] + 1
            yield "point", point(key, rev)
        yield "twoHop", (dict(op="query", query=TWO, batchRows=25), batches,
                         dict(type="done", revision=rev))
        yield "write", (dict(op="set", label="V", field="score", updates=[
                            dict(key=k, value=1_000_001 + k + rev) for k in (1, 2)
                         ]), [], dict(type="done", revision=rev+1, changed=2))
        yield "old", point(1, 0, pinned=True)
        yield "fresh", point(1, rev+1)
    yield "cancel", (dict(op="query", query=TWO, batchRows=25), batches[:1],
                     dict(type="error", code="cancelled"))
    yield "budget", (dict(op="query", query=TWO, steps=1), [], dict(type="error", code="budget"))
    yield "recovered", point(2, 100)
    yield "unpin", (dict(op="unpin"), [], dict(type="done", revision=100))
    yield "info", info(100)


def transcript(plan):
    for kind, (request, batches, _) in plan:
        yield request
        for _ in batches:
            yield dict(op="cancel" if kind == "cancel" else "next")


def validate(plan, raw, report):
    lines = io.BytesIO(raw)

    def receive():
        line = lines.readline(P1_FRAME_BYTES + 1)
        require(len(line) <= P1_FRAME_BYTES and line.endswith(b"\n"), "incomplete or oversized response")
        return read_object(line)

    report["outputSha256"] = hashlib.sha256(raw).hexdigest()
    for i, (kind, (_, batches, terminal)) in enumerate(plan):
        for batch in batches:
            exact(receive(), batch, f"batch {i} ({kind})")
        frame = receive()
        check_session_terminal(kind, frame, terminal)
        if kind == "info":
            if i == 0:
                require(type(frame["openMs"]) in (int, float) and math.isfinite(frame["openMs"])
                        and frame["openMs"] > 0, "invalid open timing")
                require(type(frame["logicalBytes"]) is int and 0 < frame["logicalBytes"] <= 2**32,
                        "invalid logical size")
                report["initial"] = frame
            else:
                exact(frame, {**report["initial"], "revision": 100}, "stable audited owner")
        report["verified"][kind] += 1
        report["remaining"] -= 1
    require(next(lines, None) is None, "unexpected trailing response")


def run(args, report):
    spec = signature(args.scale, args.distribution)
    plan = list(requests(spec))
    script = "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in transcript(plan))
    report.update(planned=Counter(kind for kind, _ in plan), verified=Counter(),
                  remaining=len(plan), inputSha256=hashlib.sha256(script.encode()).hexdigest())
    cli = args.cli.resolve(strict=True)
    root = args.workspace.resolve(strict=True)
    source = root / "graph.pavo"
    before = state(source, spec)
    marker = root / ("workload-rebuilt.json" if args.scale == "large" else "workload-input.json")
    require(marker.is_file() and not marker.is_symlink() and marker.stat().st_size <= 64 * 1024,
            "invalid fixture marker")
    exact(read_object(marker.read_bytes()), before, "fixture")
    report.update(fixture=before, cliSha256=fingerprint(cli), limitBytes=128 * 2**20)
    report["limitContext"] = install(report["limitBytes"])
    with tempfile.TemporaryDirectory(dir=root, prefix="p1-") as tmp:
        db = Path(tmp) / "clone.pavo"
        shutil.copyfile(source, db)
        exact(state(db, spec), before, "private copy")
        metrics, raw, error = execute([cli, "--disk-session", db, "--write",
                                       "--max-graph-bytes", "4294967296"],
                                      tmp, script=script, timeout=3600)
        report.update(process=metrics, stderr=error)
        exact(state(source, spec), before, "source changed")
        exact(fingerprint(cli), report["cliSha256"], "binary changed")
        validate(plan, raw, report)
        exact(metrics["exit"], 0, "worker exit")
        require("timeoutSeconds" not in metrics, "writer timed out")
        sizes = metrics["streamFileBytes"]
        exact(sizes["stderr"], 0, "diagnostic bytes")
        exact(error, "", "worker diagnostics")
        exact(sizes["stdin"], len(script.encode()), "stdin length")
        exact(sizes["stdout"], len(raw), "stdout length")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, default=TARGET / ("pavo" + SUFFIX))
    p.add_argument("--workspace", type=Path, required=True)
    p.add_argument("--scale", choices=SIZES, required=True)
    p.add_argument("--distribution", choices=("uniform", "long-tail"), required=True)
    p.add_argument("--report", type=Path, required=True)
    p.add_argument("--revision", help="source identity if shipped without Git metadata")
    args = p.parse_args()
    report = dict(status="FAIL", revision=args.revision or revision(),
                  utc=datetime.now(timezone.utc).isoformat(), os=platform.system(),
                  arch=platform.machine(), driverSha256=fingerprint(Path(__file__)),
                  meterSha256=fingerprint(Path(__file__).with_name("workload_process.py")))
    with args.report.open("x", encoding="utf-8") as output:
        try:
            run(args, report)
            report["status"] = "PASS"
        except (Failure, OSError, ValueError, TypeError, RuntimeError, KeyError) as exc:
            report["error"] = str(exc)
        finally:
            json.dump(report, output, indent=2, ensure_ascii=False, allow_nan=False)
    print(report["status"], report.get("error", ""))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
