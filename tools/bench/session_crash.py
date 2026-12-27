"""Interrupt a P1 two-key write on a checked, private K0 clone and verify recovery."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time

from bench import Failure, fingerprint, require
import disk_session
from result_json import read_object
import session_latency as latency
import workload_report
from session_latency import FRAME, TOTAL
from workload import TARGET, SUFFIX, revision
from workload_report import SIZES, check_session_terminal, exact, signature

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
import pavodb


def partition(spec, number):
    """Stop at the requested write without releasing the original snapshot."""
    require(type(number) is int and 1 <= number <= 100, "invalid write number")
    prefix = []
    for item in disk_session.requests(spec):
        if item[0] == "write" and item[1][2]["revision"] == number:
            return prefix, item
        prefix.append(item)
    raise Failure("fail", "target write absent from P1")


def _receipt(frame, number):
    check_session_terminal("write", frame, dict(type="done", revision=number, changed=2))


def _valid_trigger(value):
    return value in ("before", "ack") or (type(value) is int and 0 <= value <= 60000)


def reply_status(raw, trigger, number):
    """A timed kill can leave a whole reply already buffered in the pipe."""
    require(_valid_trigger(trigger) and type(number) is int and 1 <= number <= 100,
            "invalid interruption")
    require(len(raw) <= FRAME and b"\n" not in raw[:-1], "extra or oversized response")
    if trigger == "before":
        require(not raw, "response to an unsent write")
        return "notSent"
    if raw.endswith(b"\n"):
        _receipt(read_object(raw), number)
        return "ack"
    require(trigger != "ack", "expected a complete acknowledgement")
    return "partial" if raw else "missing"


def classify(reply, number, rows):
    require(type(number) is int and 1 <= number <= 100, "invalid write number")
    for state, offset in (("old", number - 1), ("new", number)):
        expected = [[1, 1_000_001 + offset], [2, 1_000_002 + offset], [3, 1_000_003]]
        if rows == expected:
            exact(rows, expected, "integer scores")
            require(reply in ("missing", "partial", "ack" if state == "new" else "notSent"),
                    "recovery contradicts receipt")
            return state
    raise Failure("fail", "mixed or unexpected scores after interruption")


def _send(proc, request):
    proc.stdin.write((json.dumps(request, separators=(",", ":")) + "\n").encode())
    proc.stdin.flush()


def _replay(proc, prefix, report):
    digest = hashlib.sha256()
    total = 0
    for i, item in enumerate(prefix):
        kind, (_, batches, terminal) = item
        for j, request in enumerate(disk_session.transcript([item])):
            _send(proc, request)
            line = proc.stdout.readline(FRAME + 1)
            total += len(line)
            require(len(line) <= FRAME and line.endswith(b"\n") and total <= TOTAL,
                    f"short or oversized reply at operation {i}")
            digest.update(line)
            frame = read_object(line)
            if j < len(batches):
                exact(frame, batches[j], f"batch {i}.{j}")
            else:
                check_session_terminal(kind, frame, terminal)
                if kind == "info":
                    exact(frame["format"], 2, "indexed v2 format")
                    require(type(frame["logicalBytes"]) is int and 0 < frame["logicalBytes"] <= 2**32,
                            "invalid logical size")
                    report["initial"] = frame
    report.update(priorOperations=len(prefix), priorWrites=sum(k == "write" for k, _ in prefix),
                  prefixOutputSha256=digest.hexdigest())


def interrupt(cli, db, spec, number, trigger, timeout, report):
    prefix, (_, (request, _, _)) = partition(spec, number)
    command = [cli, "--disk-session", db, "--write", "--max-graph-bytes", str(2**32)]
    expired = threading.Event()
    with tempfile.TemporaryFile(dir=db.parent) as errors, subprocess.Popen(
            command, cwd=db.parent, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=errors) as proc:
        def abort():
            expired.set()
            proc.kill()

        timer = None
        try:
            timer = threading.Timer(timeout, abort)
            timer.start()
            _replay(proc, prefix, report)
            exact(report["priorWrites"], number - 1, "prefix length")
            report["priorBytes"] = db.stat().st_size
            buffered = b""
            if trigger != "before":
                _send(proc, request)
                start = time.perf_counter_ns()
                if trigger == "ack":
                    buffered = proc.stdout.readline(FRAME + 1)
                    exact(reply_status(buffered, trigger, number), "ack", "ack trigger")
                else:
                    due = start + trigger * 1_000_000
                    while (remaining := due - time.perf_counter_ns()) > 0:
                        if expired.wait(remaining / 1e9):
                            raise subprocess.TimeoutExpired(command, timeout)
            require(proc.poll() is None, "writer exited before interruption")
            if trigger != "before":
                report["flushToKillNs"] = time.perf_counter_ns() - start
            proc.kill()
            # Popen.kill may itself discover a process that exited after poll.
            require(proc.returncode is None, "writer exited during interruption")
            proc.wait(timeout=timeout)
            raw = buffered + proc.stdout.read(FRAME + 1)
        finally:
            try:
                if timer is not None:
                    timer.cancel()
                    if timer.ident is not None:
                        timer.join()
            finally:
                if proc.returncode is None:
                    proc.kill()
                    proc.wait()
            if expired.is_set():
                raise subprocess.TimeoutExpired(command, timeout)
        exact(proc.returncode, 1 if os.name == "nt" else -signal.SIGKILL, "interrupted writer exit")
        require(not errors.seek(0, 2), "unexpected writer diagnostics")
    report.update(exit=proc.returncode, replyBytes=len(raw), replySha256=hashlib.sha256(raw).hexdigest(),
                  interruptedBytes=db.stat().st_size)
    report["reply"] = reply_status(raw, trigger, number)


def recover(cli, db, number, timeout, report):
    start = time.perf_counter_ns()
    with pavodb.DiskSession(db, cli=cli, write=True, max_graph_bytes=2**32, timeout=timeout) as owner:
        report["openNs"] = time.perf_counter_ns() - start
        info = owner.info()
        expected = dict(latency.reopen_frames(report["initial"])[0], writable=True)
        check_session_terminal("info", info, expected)
        rows = []
        for key in (1, 2, 3):
            result = owner.query(disk_session.POINT, {"id": key})
            exact(result.columns, ["id", "score"], "score columns")
            exact(len(result.rows), 1, "point count")
            rows.append(result.rows[0])
        report["scores"] = rows
        report["recovered"] = classify(report["reply"], number, rows)
        # A distinct update on the clone proves it remains writable in either state.
        updates = [dict(key=k, value=1_000_000 + k + number + 1) for k in (1, 2)]
        report["followup"] = owner.set("V", "score", updates)
        _receipt(report["followup"], 1)
        start = time.perf_counter_ns()
    report["closeNs"] = time.perf_counter_ns() - start
    report["reopen"] = latency.reopen(cli, db, report["initial"], timeout, writes=number + 1)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--cli", type=Path, default=TARGET / ("pavo" + SUFFIX))
    parser.add_argument("--workspace", type=Path, required=True)
    parser.add_argument("--scale", choices=SIZES, required=True)
    parser.add_argument("--distribution", choices=("uniform", "long-tail"), required=True)
    parser.add_argument("--write-number", type=int, required=True)
    parser.add_argument("--trigger", required=True, help="before, ack, or 0..60000 ms after flush")
    parser.add_argument("--windows-sparse-copy", action="store_true")
    parser.add_argument("--timeout", type=int, default=900)
    parser.add_argument("--revision", help="full source commit, defaults to HEAD")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args(argv)
    if re.fullmatch("[0-9]{1,5}", args.trigger):
        args.trigger = int(args.trigger)
    if not _valid_trigger(args.trigger):
        parser.error("--trigger must be before, ack, or an integer from 0 to 60000")
    if not 1 <= args.write_number <= 100 or not 1 <= args.timeout <= 86400:
        parser.error("expected write number 1..100 and timeout 1..86400 seconds")
    if type(args.trigger) is int and args.trigger >= args.timeout * 1000:
        parser.error("delay must be shorter than the writer timeout")
    if args.windows_sparse_copy and sys.platform != "win32":
        parser.error("--windows-sparse-copy requires Windows")
    commit = revision() if args.revision is None else args.revision
    if not re.fullmatch("[a-f0-9]{40}", commit or ""):
        parser.error("expected a full source revision")
    spec = signature(args.scale, args.distribution)
    report = dict(format=1, status="FAIL", utc=datetime.now(timezone.utc).isoformat(),
                  os=platform.system(), revision=commit, timeoutSeconds=args.timeout,
                  writeNumber=args.write_number, trigger=args.trigger)
    try:
        with args.report.open("x", encoding="utf-8") as output:
            try:
                helpers = (disk_session, latency, workload_report, pavodb)
                files = [Path(__file__), *(Path(m.__file__) for m in helpers)]
                report["sources"] = {p.name: fingerprint(p) for p in files}
                with latency.private_copy(args, spec, report) as (cli, db):
                    interrupt(cli, db, spec, args.write_number, args.trigger, args.timeout, report)
                    recover(cli, db, args.write_number, args.timeout, report)
                exact({p.name: fingerprint(p) for p in files}, report["sources"], "driver sources")
                report["status"] = "PASS"
            except (Failure, OSError, ValueError, TypeError, RuntimeError, KeyError, OverflowError,
                    subprocess.SubprocessError) as error:
                report["error"] = f"{type(error).__name__}: {error}"
            json.dump(report, output, allow_nan=False)
    except OSError as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print(report["status"], report.get("reply"), report.get("recovered"), report.get("error", ""))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
