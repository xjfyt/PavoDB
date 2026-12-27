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
from result_json import read_object
from verify_soak import MAX_LINE, fingerprint, integer, require
from check_disk_clients import ALL, POINT, seed
from pavodb import DiskSession, PavoError


INITIAL = 2**63 - 1
SECOND = 10**9


def report_kind(name):
    # Linux reports retain each approximate VmHWM counter alongside the
    # largest reading observed for this child. The v1 contract is unchanged.
    return name + ("-v2" if sys.platform.startswith("linux") else "-v1")


def uses_vm_hwm(header):
    linux = header["kind"].endswith("-v2")
    require(not linux or header["platform"].startswith("Linux-"), "unexpected VmHWM source")
    return linux


def rss_sample(raw, high):
    require(integer(raw, 1), "missing RSS counter")
    if sys.platform.startswith("linux"):
        require(raw % 1024 == 0, "invalid Linux VmHWM")
        return dict(vmHwmBytes=raw, peakRssBytes=max(high, raw))
    return dict(peakRssBytes=raw)


def check_rss(item, old, linux):
    """Validate one PID's readings and count a drop in adjacent raw samples."""
    high = old["peakRssBytes"] if old else 0
    peak = item["peakRssBytes"]
    require(integer(peak, 1), "invalid peak RSS")
    if not linux:
        require(peak >= high, "decreased peak RSS")
        return 0
    raw = item["vmHwmBytes"]
    require(integer(raw, 1) and raw % 1024 == 0 and peak == max(high, raw),
            "invalid Linux VmHWM or cumulative peak")
    return int(old is not None and raw < old["vmHwmBytes"])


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


def cache_sample(stats, revision, batches, previous):
    # The initial ALL succeeds. Each write reuses it for cancellation and
    # exhaustion, then reads POINT on two versions. Each batch ends with ALL.
    return checked_cache(stats, previous, entries=2 if revision else 1,
                         lookups=1 + 4 * revision + batches)


def checked_cache(stats, previous, *, entries, lookups):
    """The two endurance probes have different lookup schedules but never evict."""
    keys = {"entries", "bytes", "hits", "misses", "skipped", "evictions", "maxEntries", "maxBytes"}
    require(type(stats) is dict and set(stats) == keys and all(integer(v) for v in stats.values()),
            "missing or malformed cache counters")
    require(stats["maxEntries"] == 16 and stats["maxBytes"] == 2**20
            and stats["entries"] == stats["misses"] == entries
            and stats["hits"] == lookups - entries
            and stats["skipped"] == stats["evictions"] == 0, "unexpected reuse or eviction")
    require(0 < stats["bytes"] <= stats["maxBytes"]
            and (previous is None or (stats["bytes"] > previous["bytes"]
                                      if entries > previous["entries"]
                                      else stats["bytes"] == previous["bytes"])),
            "unexpected cache occupancy")
    return stats


def run_batches(db, proc, path, seconds, interval, batch, marker, record, statement_cache=False):
    revision = high = 0
    previous = None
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
        extra = rss_sample(peak, high)
        high = extra["peakRssBytes"]
        if statement_cache:
            previous = cache_sample(info.get("statementCache"), revision, revision // batch, previous)
            extra["statementCache"] = previous
        record(kind="sample", elapsedNs=elapsed, wallNs=wall_elapsed, **extra,
               revision=revision, score=INITIAL - revision, handles=handles,
               fileBytes=path.stat().st_size)
        if revision:
            remaining_ns = seconds * SECOND - elapsed
            stopped = soak.wait_for_stop(marker, min(interval, remaining_ns / SECOND),
                                         since=(start + elapsed) / SECOND)
            if stopped or remaining_ns <= 0:
                return revision, stopped
        for _ in range(batch):
            revision = exercise(db, revision)
        soak.verify(db, INITIAL - revision, 0)


def run(cli, report, seconds, interval, batch, *, stop_file=None, statement_cache=False):
    check_limits(seconds, interval, batch)
    marker = soak.prepare_stop_file(stop_file, report)
    digest = fingerprint(cli)
    with report.open("x", encoding="utf-8") as out:
        run_id = uuid.uuid4().hex
        started = False

        def record(**fields):
            print(json.dumps(dict(runId=run_id, writerPid=proc.pid, **fields), allow_nan=False),
                  file=out, flush=True)

        try:
            with tempfile.TemporaryDirectory() as root:
                path = Path(root) / "writer.pavo"
                seed(cli, path)
                with DiskSession(path, cli=cli, write=True, profile_open=True,
                                 statement_cache=statement_cache) as db:
                    proc = db._proc
                    soak.verify(db, INITIAL, 0)
                    kind = report_kind("writer-cache" if statement_cache else "writer")
                    record(kind=kind, cliSha256=digest, platform=platform.platform(),
                           seconds=seconds, interval=interval, batch=batch,
                           started=datetime.now(timezone.utc).isoformat())
                    started = True
                    revision, stopped = run_batches(db, proc, path, seconds, interval, batch,
                                                    marker, record, statement_cache)
                require(proc.returncode == 0, "writer did not close normally")
                require(fingerprint(cli) == digest, "CLI changed")
                soak.verify_reader(cli, path, INITIAL - revision, 0)
            stopped = stopped or soak.stop_requested(marker)
        except BaseException as error:
            if started:
                record(kind="failed", error=type(error).__name__)
            raise
        end = (dict(kind="stopped", stopReason="stop-file") if stopped else dict(kind="closed"))
        record(**end, exitCode=proc.returncode, reopenedScore=INITIAL - revision,
               acknowledged=revision, cancelled=revision, exhausted=revision)


class IncompleteRun(ValueError):
    """A valid prefix lacks a terminal record."""


def verify(stream, digest):
    """Check one complete run, including the initial sample and clean close."""
    header = None
    samples = elapsed = last_wall = drops = 0
    old = None
    status = None
    counters = ("handles", "peakRssBytes", "fileBytes")
    cache = None
    identity = {"runId", "writerPid", "kind"}
    for line in iter(lambda: stream.readline(MAX_LINE + 1), b""):
        require(status is None and len(line) <= MAX_LINE and line.endswith(b"\n"),
                "extra or bad record")
        r = read_object(line)
        require(type(r) is dict and identity <= r.keys() and integer(r["writerPid"], 1, 2**32 - 1),
                "invalid writer identity")
        if header is None:
            require(r["kind"] in ("writer-v1", "writer-cache-v1", "writer-v2", "writer-cache-v2")
                    and set(r) == identity | {
                "cliSha256", "platform", "seconds", "interval", "batch", "started"}, "bad header")
            require(isinstance(r["runId"], str) and re.fullmatch("[0-9a-f]{32}", r["runId"])
                    and isinstance(r["platform"], str) and r["platform"].strip()
                    and isinstance(r["started"], str) and r["started"].endswith("+00:00")
                    and datetime.fromisoformat(r["started"]).tzinfo == timezone.utc, "bad start")
            require(digest == r["cliSha256"], "CLI digest mismatch")
            check_limits(r["seconds"], r["interval"], r["batch"])
            duration = r["seconds"] * SECOND
            linux = uses_vm_hwm(r)
            header = r
            continue
        require(r["runId"] == header["runId"] and r["writerPid"] == header["writerPid"],
                "changed writer")
        if r["kind"] == "failed":
            require(set(r) == identity | {"error"} and isinstance(r["error"], str) and r["error"],
                    "invalid failure")
            status, failure = "fail", r["error"]
            continue
        if r["kind"] in ("closed", "stopped"):
            stopped = r["kind"] == "stopped"
            reason = {"stopReason"} if stopped else set()
            keys = {"exitCode", "reopenedScore", "acknowledged", "cancelled", "exhausted"}
            require(samples >= 2 and (stopped or elapsed >= duration)
                    and set(r) == identity | keys | reason
                    and (not stopped or r["stopReason"] == "stop-file")
                    and all(integer(r[k]) for k in keys) and r["exitCode"] == 0
                    and r["reopenedScore"] == INITIAL - revision
                    and r["acknowledged"] == r["cancelled"] == r["exhausted"] == revision,
                    "incomplete run or reopen")
            status = "stopped" if stopped else "pass"
            continue
        fields = {"elapsedNs", "wallNs", "revision", "score", *counters}
        if linux:
            fields.add("vmHwmBytes")
        if header["kind"].startswith("writer-cache-"):
            cache = cache_sample(r.pop("statementCache", None), samples * header["batch"], samples, cache)
        require(r["kind"] == "sample" and set(r) == identity | fields
                and all(integer(r[k]) for k in fields) and all(r[k] > 0 for k in counters),
                "invalid sample")
        revision = samples * header["batch"]
        require(r["revision"] == revision and r["score"] == INITIAL - revision,
                "skipped or repeated batch")
        gap = r["elapsedNs"] - elapsed
        # As with shared readers, a short batch can finish within one wall-clock tick.
        wall = r["wallNs"]
        require(elapsed < duration
                and (wall > last_wall or (wall == last_wall and gap <= SECOND // 20))
                and abs(r["elapsedNs"] - wall) <= 5 * SECOND, "invalid sample time")
        if samples:
            interval = header["interval"] * SECOND
            pause = min(interval, duration - elapsed) if samples > 1 else 0
            require(0 < gap <= pause + 60 * SECOND and gap + SECOND // 20 >= pause,
                    "missing or delayed batch")
        else:
            require(gap == r["wallNs"] == 0, "nonzero initial sample")
        drops += check_rss(r, old, linux)
        old = r
        last = {k: r[k] for k in counters}
        if not samples:
            first = maximum = last
        else:
            maximum = {k: max(maximum[k], last[k]) for k in counters}
        elapsed, last_wall = r["elapsedNs"], wall
        samples += 1
    require(header is not None, "empty report")
    if status is None:
        raise IncompleteRun("no confirmed close")
    if status == "fail":
        return dict(status=status, error=failure, samples=samples, cliSha256=digest)
    extra = {"statementCache": cache} if cache is not None else {}
    if linux:
        extra["vmHwmDrops"] = drops
    return dict(status=status, cliSha256=digest, platform=header["platform"], samples=samples,
                elapsedSeconds=elapsed / SECOND, requestedSeconds=header["seconds"],
                acknowledged=revision, cancelled=revision, exhausted=revision,
                first=first, last=last, maximum=maximum, **extra)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True, help="new JSONL file or input to --verify")
    parser.add_argument("--verify", action="store_true", help="read back only, without starting the CLI")
    parser.add_argument("--statement-cache", action="store_true", help="check cache counts on every sample")
    parser.add_argument("--stop-file", type=Path, help="create this new file to stop after a batch (exit 3)")
    parser.add_argument("--seconds", type=int)
    parser.add_argument("--interval", type=int, help="seconds between batches (1-60, default 5)")
    parser.add_argument("--batch", type=int, help="writes per batch (1-128, default 8)")
    args = parser.parse_args(argv)
    if args.verify:
        if args.statement_cache or any(x is not None for x in (
                args.seconds, args.interval, args.batch, args.stop_file)):
            parser.error("--verify only accepts --cli and --report")
    elif args.seconds is None:
        parser.error("--seconds is required for a new run")
    try:
        cli = args.cli.resolve(strict=True)
        if not args.verify:
            run(cli, args.report, args.seconds, args.interval if args.interval is not None else 5,
                args.batch if args.batch is not None else 8, stop_file=args.stop_file,
                statement_cache=args.statement_cache)
        with args.report.open("rb") as stream:
            result = verify(stream, fingerprint(cli))
    except IncompleteRun:
        result = dict(status="incomplete")
    except (OSError, ValueError, RuntimeError, OverflowError, RecursionError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, allow_nan=False))
    return {"pass": 0, "stopped": soak.STOPPED_EXIT}.get(result["status"], 1)


if __name__ == "__main__":
    raise SystemExit(main())
