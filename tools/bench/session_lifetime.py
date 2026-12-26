"""Keep one write session open on disposable data. This is separate from crash recovery."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import platform
import re
import sys
import tempfile
import time
import uuid

import soak
from verify_soak import MAX_LINE, fingerprint, integer, require, unique
from check_disk_clients import ALL, POINT, seed
from pavodb import DiskSession, PavoError


INITIAL = 2**63 - 1
SECOND = 10**9


def exercise(db, revision):
    """A partial page and an exhausted budget must leave the same writer usable."""
    old = INITIAL - revision
    reports = []
    with db.pages(ALL, page_size=1, on_profile=lambda *pair: reports.append(pair)) as pages:
        require(json.dumps(next(pages).rows) == json.dumps([[1, "甲🦚", old, True]]),
                "unexpected first page")
        if revision % 2:
            require(json.dumps(next(pages).rows) == json.dumps([[2, "B", 42, False]]),
                    "unexpected second page")
    [(partial, terminal)] = reports
    require(terminal is None and partial["complete"] is False
            and partial["batches"] == partial["rows"] == 1 + revision % 2, "lost cancellation")
    try:
        db.profile(ALL, steps=1)
    except PavoError as error:
        require(error.stage == "budget" and error.profile is not None
                and error.profile["complete"] is False, "unexpected budget result")
    else:
        raise ValueError("budget was ignored")
    db.pin()
    receipt = db.set("V", "score", [{"key": 1, "value": old - 1}])
    require(receipt["changed"] == 1 and receipt["revision"] == revision + 1, "bad receipt")
    for pinned, version in [(True, revision), (False, revision + 1)]:
        result = db.profile(POINT, {"id": 1}, pinned=pinned, timing=not pinned)
        require(result.revision == version and result.profile["complete"] is True
                and json.dumps(result.rows) == json.dumps([[INITIAL - version]]), "stale snapshot")
    db.unpin()
    return receipt["revision"]


def check_limits(seconds, interval, batch):
    require(integer(seconds, 1, 604800) and integer(interval, 1, 60)
            and integer(batch, 1, 128), "invalid duration or load")


def run(cli, report, seconds, interval, batch):
    check_limits(seconds, interval, batch)
    digest = fingerprint(cli)
    with report.open("x", encoding="utf-8") as out, tempfile.TemporaryDirectory() as root:
        path = Path(root) / "writer.pavo"
        seed(cli, path)
        run_id = uuid.uuid4().hex

        def record(**fields):
            print(json.dumps(dict(runId=run_id, writerPid=proc.pid, **fields), allow_nan=False),
                  file=out, flush=True)

        with DiskSession(path, cli=cli, write=True, profile_open=True) as db:
            proc = db._proc
            revision = 0
            soak.verify(db, INITIAL, 0)
            record(kind="writer-v1", cliSha256=digest, platform=platform.platform(), seconds=seconds,
                   interval=interval, batch=batch, started=datetime.now(timezone.utc).isoformat())
            while True:
                require(db._proc is proc and proc.poll() is None, "writer replaced or stopped")
                info = db.info()
                require(info["revision"] == revision and info["audits"] == 1, "writer reopened")
                handles, peak = soak.sample(proc)
                require(handles > 0 and peak > 0, "missing process counters")
                if revision:
                    elapsed, wall_elapsed = time.perf_counter_ns() - start, time.time_ns() - wall
                else:
                    start, wall = time.perf_counter_ns(), time.time_ns()
                    elapsed = wall_elapsed = 0
                record(kind="sample", elapsedNs=elapsed, wallNs=wall_elapsed,
                       revision=revision, score=INITIAL - revision, handles=handles,
                       peakRssBytes=peak, fileBytes=path.stat().st_size)
                if revision and elapsed >= seconds * SECOND:
                    break
                if revision:
                    time.sleep(min(interval, seconds - elapsed / SECOND))
                for _ in range(batch):
                    revision = exercise(db, revision)
                soak.verify(db, INITIAL - revision, 0)
        require(proc.returncode == 0, "writer did not close normally")
        require(fingerprint(cli) == digest, "CLI changed")
        soak.verify_reader(cli, path, INITIAL - revision, 0)
        record(kind="closed", exitCode=proc.returncode, reopenedScore=INITIAL - revision,
               acknowledged=revision, cancelled=revision, exhausted=revision)


def verify(stream, digest):
    """Check one complete run, including the initial sample and clean close."""
    header = None
    samples = elapsed = last_wall = 0
    closed = False
    counters = ("handles", "peakRssBytes", "fileBytes")
    identity = {"runId", "writerPid", "kind"}
    for line in iter(lambda: stream.readline(MAX_LINE + 1), b""):
        require(not closed and len(line) <= MAX_LINE and line.endswith(b"\n"), "extra or bad record")
        r = json.loads(line.decode("utf-8"), object_pairs_hook=unique)
        require(type(r) is dict and identity <= r.keys() and integer(r["writerPid"], 1, 2**32 - 1),
                "invalid writer identity")
        if header is None:
            require(r["kind"] == "writer-v1" and set(r) == identity | {
                "cliSha256", "platform", "seconds", "interval", "batch", "started"}, "bad header")
            require(isinstance(r["runId"], str) and re.fullmatch("[0-9a-f]{32}", r["runId"])
                    and isinstance(r["platform"], str) and r["platform"].strip()
                    and isinstance(r["started"], str) and r["started"].endswith("+00:00")
                    and datetime.fromisoformat(r["started"]).tzinfo == timezone.utc, "bad start")
            require(digest == r["cliSha256"], "CLI digest mismatch")
            check_limits(r["seconds"], r["interval"], r["batch"])
            duration = r["seconds"] * SECOND
            header = r
            continue
        require(r["runId"] == header["runId"] and r["writerPid"] == header["writerPid"],
                "changed writer")
        if r["kind"] == "closed":
            keys = {"exitCode", "reopenedScore", "acknowledged", "cancelled", "exhausted"}
            require(samples >= 2 and elapsed >= duration and set(r) == identity | keys
                    and all(integer(r[k]) for k in keys) and r["exitCode"] == 0
                    and r["reopenedScore"] == INITIAL - revision
                    and r["acknowledged"] == r["cancelled"] == r["exhausted"] == revision,
                    "incomplete run or reopen")
            closed = True
            continue
        fields = {"elapsedNs", "wallNs", "revision", "score", *counters}
        require(r["kind"] == "sample" and set(r) == identity | fields
                and all(integer(r[k]) for k in fields) and all(r[k] > 0 for k in counters),
                "invalid sample")
        revision = samples * header["batch"]
        require(r["revision"] == revision and r["score"] == INITIAL - revision,
                "skipped or repeated batch")
        gap = r["elapsedNs"] - elapsed
        require(elapsed < duration and r["wallNs"] >= last_wall
                and abs(r["elapsedNs"] - r["wallNs"]) <= 5 * SECOND, "invalid sample time")
        if samples:
            interval = header["interval"] * SECOND
            pause = min(interval, duration - elapsed) if samples > 1 else 0
            require(0 < gap <= pause + 60 * SECOND and gap + SECOND // 20 >= pause,
                    "missing or delayed batch")
        else:
            require(gap == r["wallNs"] == 0, "nonzero initial sample")
        last = {k: r[k] for k in counters}
        if not samples:
            first = maximum = last
        else:
            require(last["peakRssBytes"] >= maximum["peakRssBytes"], "decreased peak RSS")
            maximum = {k: max(maximum[k], last[k]) for k in counters}
        elapsed, last_wall = r["elapsedNs"], r["wallNs"]
        samples += 1
    require(closed, "no confirmed close")
    return dict(status="pass", cliSha256=digest, platform=header["platform"], samples=samples,
                elapsedSeconds=elapsed / SECOND, requestedSeconds=header["seconds"],
                acknowledged=revision, cancelled=revision, exhausted=revision,
                first=first, last=last, maximum=maximum)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True, help="new JSONL file or input to --verify")
    parser.add_argument("--verify", action="store_true", help="read back only, without starting the CLI")
    parser.add_argument("--seconds", type=int)
    parser.add_argument("--interval", type=int, help="seconds between batches (1-60, default 5)")
    parser.add_argument("--batch", type=int, help="writes per batch (1-128, default 8)")
    args = parser.parse_args(argv)
    if args.verify:
        if any(x is not None for x in (args.seconds, args.interval, args.batch)):
            parser.error("--verify only accepts --cli and --report")
    elif args.seconds is None:
        parser.error("--seconds is required for a new run")
    try:
        cli = args.cli.resolve(strict=True)
        if not args.verify:
            run(cli, args.report, args.seconds, args.interval if args.interval is not None else 5,
                args.batch if args.batch is not None else 8)
        with args.report.open("rb") as stream:
            print(json.dumps(verify(stream, fingerprint(cli)), allow_nan=False))
    except (OSError, ValueError, RuntimeError, OverflowError, RecursionError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
