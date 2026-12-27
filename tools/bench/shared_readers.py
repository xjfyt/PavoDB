"""Keep two independent readers on one disposable graph and alternate paused pages."""
import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import json
from pathlib import Path
import platform
import re
import subprocess
import sys
import tempfile
import time
import uuid

import soak
from result_json import read_object
from session_lifetime import (INITIAL, SECOND, IncompleteRun, check_limits, check_rss,
                              checked_cache, report_kind, rss_sample, uses_vm_hwm)
from verify_soak import MAX_LINE, fingerprint, integer, require
from check_disk_clients import ALL, POINT, seed
from pavodb import DiskSession, PavoError


def point(db, key, expected):
    result = db.profile(POINT, {"id": key})
    require(result.columns == ["score"] and result.revision == 0
            and result.profile["complete"] is True
            and json.dumps(result.rows) == json.dumps([[expected]]), "incorrect point read")


def exercise(paused, peer):
    reports = []
    with paused.pages(ALL, page_size=1, on_profile=lambda *p: reports.append(p)) as pages:
        page = next(pages, None)
        require(page is not None and page.columns == ["id", "name", "score", "active"]
                and json.dumps(page.rows) == json.dumps([[1, "甲🦚", INITIAL, True]]),
                "incorrect first page")
        point(peer, 1, INITIAL)
        try:
            peer.profile(ALL, steps=1)
        except PavoError as error:
            require(error.stage == "budget" and error.profile is not None
                    and error.profile["complete"] is False, "unexpected budget result")
        else:
            raise ValueError("budget was ignored")
    [(partial, revision)] = reports
    require(revision is None and partial["complete"] is False
            and partial["batches"] == partial["rows"] == 1, "lost cancellation")
    point(paused, 2, 42)
    point(peer, 3, 30)


def observe(db, proc, split_hits, high):
    require(db._proc is proc and proc.poll() is None, "reader replaced or stopped")
    info = db.info()
    require(info["writable"] is False and info["revision"] == 0 and info["audits"] == 1,
            "reader changed")
    handles, peak = soak.sample(proc)
    return dict(handles=handles, splitHits=split_hits,
                statementCache=info["statementCache"], **rss_sample(peak, high))


class Progress:
    """Apply the same checks before recording a sample and during offline review."""

    def __init__(self, header, digest):
        self.header = h = header
        require(set(h) == {"kind", "runId", "readerPids", "cliSha256", "fileSha256",
                           "started", "platform", "seconds", "interval"}
                and h["kind"] in ("shared-readers-v1", "shared-readers-v2"), "bad header")
        require(isinstance(h["runId"], str) and re.fullmatch("[0-9a-f]{32}", h["runId"])
                and isinstance(h["platform"], str) and h["platform"].strip()
                and isinstance(h["started"], str) and h["started"].endswith("+00:00")
                and datetime.fromisoformat(h["started"]).tzinfo == timezone.utc, "bad identity")
        require(h["cliSha256"] == digest and all(
            isinstance(v, str) and re.fullmatch("[0-9a-f]{64}", v)
            for v in (digest, h["fileSha256"])), "invalid digest")
        check_limits(h["seconds"], h["interval"], 1)
        self.elapsed = self.wall = self.samples = 0
        self.linux = uses_vm_hwm(h)
        self.drops = [0, 0]
        self.first = self.last = self.maximum = None
        self.identity(h)

    def identity(self, r):
        pids = r.get("readerPids")
        require(isinstance(pids, list) and len(pids) == 2 and pids[0] != pids[1]
                and all(integer(pid, 1, 2**32 - 1) for pid in pids)
                and pids == self.header["readerPids"] and r.get("runId") == self.header["runId"],
                "changed or invalid readers")

    def sample(self, r):
        self.identity(r)
        n = self.samples
        require(set(r) == {"kind", "runId", "readerPids", "round", "elapsedNs", "wallNs",
                           "fileSha256", "readers"} and r["kind"] == "sample"
                and integer(r["round"]) and r["round"] == n
                and r["fileSha256"] == self.header["fileSha256"], "bad sample or file changed")
        elapsed, wall = r["elapsedNs"], r["wallNs"]
        duration = self.header["seconds"] * SECOND
        require(integer(elapsed) and integer(wall) and self.elapsed < duration
                and abs(elapsed - wall) <= 5 * SECOND, "invalid sample time")
        if n:
            # Round one starts immediately. The final wait may be shorter.
            pause = min(self.header["interval"] * SECOND, duration - self.elapsed) if n > 1 else 0
            gap = elapsed - self.elapsed
            # A first round may finish within one Windows wall-clock tick.
            require((wall > self.wall or (wall == self.wall and gap <= SECOND // 20))
                    and 0 < gap <= pause + 60 * SECOND
                    and gap + SECOND // 20 >= pause, "missing or delayed round")
        else:
            require(elapsed == wall == 0, "nonzero initial time")
        readers = r["readers"]
        require(isinstance(readers, list) and len(readers) == 2, "missing reader measurements")
        fields = {"handles", "peakRssBytes", "splitHits", "statementCache"}
        if self.linux:
            fields.add("vmHwmBytes")
        drops = []
        for i, item in enumerate(readers):
            require(isinstance(item, dict) and set(item) == fields
                and integer(item["handles"], 1)
                and integer(item["splitHits"]), "invalid counters")
            # After the initial ALL each round adds two scans and three POINTs.
            old = self.last[i] if n else None
            checked_cache(item["statementCache"], old["statementCache"] if n else None,
                          entries=2 if n else 1, lookups=1 + 5 * n)
            # Before swapping roles the paused child has issued two reads and
            # its peer three. Both children must account only for their own work.
            require(item["splitHits"] == (5 * (n - 1) + 1 + i if n else 0),
                    "unexpected per-reader cache hits")
            drops.append(check_rss(item, old, self.linux))
        require(readers[0]["statementCache"] == readers[1]["statementCache"],
                "unequal caches after swapping roles")
        if not n:
            self.first = readers
            self.maximum = [{k: item[k] for k in ("handles", "peakRssBytes")} for item in readers]
        for high, item in zip(self.maximum, readers):
            for k in high:
                high[k] = max(high[k], item[k])
        self.drops = [total + step for total, step in zip(self.drops, drops)]
        self.last = readers
        self.elapsed, self.wall = elapsed, wall
        self.samples += 1

    def finish(self, r):
        self.identity(r)
        n = self.samples - 1
        common = {"kind", "runId", "readerPids"}
        result = dict(cliSha256=self.header["cliSha256"], platform=self.header["platform"],
                      readerPids=r["readerPids"], samples=self.samples)
        if r.get("kind") == "failed":
            require(set(r) == common | {"error"} and isinstance(r["error"], str)
                    and r["error"].strip(), "invalid failure")
            return dict(result, status="fail", error=r["error"])
        stopped = r.get("kind") == "stopped"
        fields = {"exitCodes", "fileSha256", "reopenedScore", "cancelled", "exhausted"}
        require(set(r) == common | fields | ({"stopReason"} if stopped else set())
                and n > 0 and (r["stopReason"] == "stop-file" if stopped else
                               r["kind"] == "closed" and self.elapsed >= self.header["seconds"] * SECOND)
                and r["exitCodes"] == [0, 0] and all(integer(x) for x in r["exitCodes"])
                and r["fileSha256"] == self.header["fileSha256"]
                and all(integer(r[k]) for k in ("reopenedScore", "cancelled", "exhausted"))
                and r["reopenedScore"] == INITIAL and r["cancelled"] == r["exhausted"] == n * 2,
                "incomplete rounds, close or reopen")
        if self.linux:
            result["vmHwmDrops"] = self.drops
        return dict(result, status="stopped" if stopped else "pass", rounds=n,
                    elapsedSeconds=self.elapsed / SECOND, requestedSeconds=self.header["seconds"],
                    fileSha256=r["fileSha256"], cancelled=n * 2, exhausted=n * 2,
                    first=self.first, last=self.last, maximum=self.maximum)


def verify(stream, digest):
    progress = result = None
    for line in iter(lambda: stream.readline(MAX_LINE + 1), b""):
        require(result is None and len(line) <= MAX_LINE and line.endswith(b"\n"),
                "extra or malformed record")
        row = read_object(line)
        if progress is None:
            progress = Progress(row, digest)
        elif row.get("kind") == "sample":
            progress.sample(row)
        else:
            result = progress.finish(row)
    require(progress is not None, "empty report")
    if result is None:
        raise IncompleteRun("no confirmed close")
    return result


def run(cli, report, seconds, interval, *, stop_file=None):
    check_limits(seconds, interval, 1)
    marker = soak.prepare_stop_file(stop_file, report)
    digest = fingerprint(cli)
    with report.open("x", encoding="utf-8") as out:
        def record(row):
            print(json.dumps(row, allow_nan=False), file=out, flush=True)

        progress = None
        try:
            with tempfile.TemporaryDirectory() as root:
                path = Path(root) / "readers.pavo"
                seed(cli, path)
                original = fingerprint(path)
                with ExitStack() as stack:
                    readers = [stack.enter_context(DiskSession(
                        path, cli=cli, statement_cache=True, profile_open=True)) for _ in range(2)]
                    procs = [db._proc for db in readers]
                    identity = dict(runId=uuid.uuid4().hex, readerPids=[p.pid for p in procs])
                    header = dict(identity, kind=report_kind("shared-readers"), seconds=seconds,
                                  interval=interval, cliSha256=digest, fileSha256=original,
                                  platform=platform.platform(),
                                  started=datetime.now(timezone.utc).isoformat())
                    progress = Progress(header, digest)
                    record(header)
                    for db in readers:
                        soak.verify(db, INITIAL, 0)
                    hits = [0, 0]
                    while True:
                        n = progress.samples
                        stats = [observe(db, procs[i], hits[i],
                                         progress.last[i]["peakRssBytes"] if n else 0)
                                 for i, db in enumerate(readers)]
                        current = fingerprint(path)
                        if n:
                            elapsed = time.perf_counter_ns() - start
                            wall = time.time_ns() - epoch
                        else:
                            start, epoch = time.perf_counter_ns(), time.time_ns()
                            elapsed = wall = 0
                        row = dict(identity, kind="sample", round=n, elapsedNs=elapsed, wallNs=wall,
                                   readers=stats, fileSha256=current)
                        progress.sample(row)
                        record(row)
                        if n:
                            remaining = seconds * SECOND - elapsed
                            stopped = soak.wait_for_stop(marker, min(interval, remaining / SECOND),
                                                         since=(start + elapsed) / SECOND)
                            if stopped or remaining <= 0:
                                break
                        exercise(*readers)
                        hits = [db.info()["statementCache"]["hits"] for db in readers]
                        exercise(*reversed(readers))
                exits = [p.returncode for p in procs]
                require(exits == [0, 0], "readers did not close normally")
                require(fingerprint(cli) == digest and fingerprint(path) == original,
                        "CLI or file changed on close")
                soak.verify_reader(cli, path, INITIAL, 0)
                final = fingerprint(path)
                require(fingerprint(cli) == digest and final == original, "CLI or file changed")
            stopped = stopped or soak.stop_requested(marker)
        except BaseException as exc:
            if progress is not None:
                record(dict(identity, kind="failed", error=type(exc).__name__))
            raise
        end = dict(kind="stopped", stopReason="stop-file") if stopped else dict(kind="closed")
        record(dict(identity, **end, exitCodes=exits, fileSha256=final, reopenedScore=INITIAL,
                    cancelled=n * 2, exhausted=n * 2))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True, help="new JSONL file or input to --verify")
    parser.add_argument("--verify", action="store_true", help="check the report without running a CLI")
    parser.add_argument("--seconds", type=int)
    parser.add_argument("--interval", type=int, help="seconds between rounds (1-60, default 5)")
    parser.add_argument("--stop-file", type=Path, help="create this file to stop after a round (exit 3)")
    args = parser.parse_args(argv)
    if args.verify:
        if any(x is not None for x in (args.seconds, args.interval, args.stop_file)):
            parser.error("--verify only accepts --cli and --report")
    elif args.seconds is None:
        parser.error("--seconds is required for a new run")
    try:
        cli = args.cli.resolve(strict=True)
        if not args.verify:
            run(cli, args.report, args.seconds, 5 if args.interval is None else args.interval,
                stop_file=args.stop_file)
        with args.report.open("rb") as stream:
            result = verify(stream, fingerprint(cli))
    except IncompleteRun:
        result = dict(status="incomplete")
    except (OSError, ValueError, RuntimeError, OverflowError, subprocess.SubprocessError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, allow_nan=False))
    return {"pass": 0, "stopped": soak.STOPPED_EXIT}.get(result["status"], 1)


if __name__ == "__main__":
    raise SystemExit(main())
