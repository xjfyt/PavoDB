"""Verify a single soak JSONL stream offline. No database or child process is opened."""
import argparse
from datetime import datetime, timedelta
import hashlib
import json
from pathlib import Path
import re
import sys


DAY = 86_400
MAX_LINE = 16_384
MAX_GAP = 5
STOPPED_EXIT = 3
IDENTITY = ("started", "platform", "binarySha256", "requestedSeconds", "batch", "pauseSeconds")
COUNTS = ("acknowledged", "cancelled", "disconnects", "backups")
PEAKS = ("maxHandles", "maxPeakRssBytes", "maxDiskBytes")
DURATIONS = ("slowestRecoverySeconds", "longestCycleSeconds")
RUN = ("schemaVersion", "runId", "driverPid", "lostReceipt")
UNKNOWN = ("unconfirmedOld", "unconfirmedNew")


def score_pair(committed):
    # Start from the fixture's two scores. Change both values on every
    # transition while retaining the two-digit encoded widths.
    return [42 + committed % 58, 30 + committed % 69]


def fingerprint(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def integer(n, low=0, high=2**64 - 1):
    return type(n) is int and low <= n <= high


def seconds(n, maximum):
    # A bounded comparison also rejects infinities and NaN.
    return type(n) in (int, float) and 0 <= n <= maximum


def unique(fields):
    obj = dict(fields)
    require(len(fields) == len(obj), "duplicate JSON key")
    return obj


def fields(row, previous):
    require(isinstance(row, dict), "expected an object")
    version = row.get("schemaVersion", 1)
    require(integer(version, 1, 2), "unknown schema")
    names = {"status", "completed24h", "elapsedSeconds", *IDENTITY, *COUNTS, *PEAKS, *DURATIONS}
    if version == 2:
        names.update((*RUN, *UNKNOWN, "wallSeconds", "cycle"))
    if row.get("status") == "fail":
        names.add("error")
    if row.get("status") == "stopped":
        require(version == 2 and row.get("stopReason") == "stop-file", "invalid stop")
        names.add("stopReason")
    require(set(row) == names, "unexpected or missing fields")
    require(row["status"] in ("running", "pass", "fail", "stopped")
            and type(row["completed24h"]) is bool,
            "invalid status")
    if previous is not None:
        require(previous["status"] == "running", "data after terminal record")
        require(previous.get("schemaVersion", 1) == version, "changed schema")
        for key in IDENTITY + (RUN if version == 2 else ()):
            require(type(row[key]) is type(previous[key]) and row[key] == previous[key],
                    f"changed {key}")
        return version
    require(row["status"] == "running", "missing initial record")
    require(isinstance(row["started"], str) and isinstance(row["platform"], str)
            and row["platform"].strip(), "invalid host or date")
    require(datetime.fromisoformat(row["started"]).utcoffset() == timedelta(0), "expected UTC")
    require(isinstance(row["binarySha256"], str) and re.fullmatch("[0-9a-f]{64}", row["binarySha256"]),
            "invalid binary identity")
    require(integer(row["requestedSeconds"], 1, 7 * DAY) and integer(row["batch"], 1, 1024)
            and seconds(row["pauseSeconds"], 60), "invalid workload")
    if version == 2:
        require(isinstance(row["runId"], str) and re.fullmatch("[0-9a-f]{32}", row["runId"])
                and integer(row["driverPid"], 1, 2**32 - 1) and type(row["lostReceipt"]) is bool,
                "invalid run identity")
    return version


def pause_bounds(previous):
    if previous["backups"] == 0:
        return 0, 60  # Initial setup instead of a pause.
    intended = min(previous["pauseSeconds"],
                   previous["requestedSeconds"] - previous["elapsedSeconds"])
    return max(0, intended - 0.05), intended + MAX_GAP


def failure_details(row, previous):
    # A failed attempt can already have changed every counter. Only the
    # preceding checked cycle belongs to the verified prefix.
    keys = ("elapsedSeconds", *COUNTS, *PEAKS, *DURATIONS, *UNKNOWN)
    last = {k: previous[k] for k in keys if k in previous} if previous["backups"] else None
    result = dict(lastComplete=last, attemptGap=None)
    cycle = row.get("cycle")
    if not isinstance(cycle, dict):
        return result
    seq, start = cycle.get("sequence"), cycle.get("startedSeconds")
    if (integer(seq, 1) and seq == previous["backups"] + 1
            and seconds(start, row["elapsedSeconds"]) and start >= previous["elapsedSeconds"]
            and previous["elapsedSeconds"] < previous["requestedSeconds"]):
        low, high = pause_bounds(previous)
        gap = start - previous["elapsedSeconds"]
        result["attemptGap"] = dict(sequence=seq, seconds=gap, minimum=low, maximum=high,
                                    inRange=low <= gap <= high)
    return result


def check_pause(cycle, prev):
    """Apply the same start deadline before execution and during offline review."""
    gap = cycle["startedSeconds"] - prev["elapsedSeconds"]
    low, high = pause_bounds(prev)
    kind = "setup delay" if prev["backups"] == 0 else "pause"
    require(low <= gap <= high,
            f"unexpected {kind} before cycle {cycle['sequence']}: {gap:.6f}s outside {low}..{high}s")


def check_cycle(row, prev):
    cycle = row["cycle"]
    names = {"sequence", "startedSeconds", "writerPid", "recoverySeconds", "handles",
             "peakRssBytes", "diskBytes", "verifiedScore", "scores", "probePid",
             "probeRecoverySeconds", "outcome"}
    require(isinstance(cycle, dict) and set(cycle) == names, "incomplete cycle")
    require(integer(cycle["sequence"], 1) and cycle["sequence"] == row["backups"],
            "invalid cycle sequence")
    require(integer(cycle["writerPid"], 1, 2**32 - 1) and cycle["writerPid"] != row["driverPid"],
            "invalid writer PID")
    start = cycle["startedSeconds"]
    require(seconds(start, row["elapsedSeconds"]), "invalid cycle start")
    check_pause(cycle, prev)
    duration = row["elapsedSeconds"] - start
    recovered = cycle["recoverySeconds"]
    require(0 < duration <= 180 and seconds(recovered, 60) and recovered > 0, "invalid recovery")
    require(integer(cycle["verifiedScore"]) and
            cycle["verifiedScore"] == 2**63 - 1 - row["acknowledged"], "acknowledged write lost")
    outcome = cycle["outcome"]
    if row["lostReceipt"]:
        require(outcome in ("old", "new") and integer(cycle["probePid"], 1, 2**32 - 1)
                and cycle["probePid"] != row["driverPid"], "invalid lost-receipt probe")
        probe = cycle["probeRecoverySeconds"]
        require(seconds(probe, 60) and probe > 0, "invalid probe recovery")
    else:
        require(outcome is None and cycle["probePid"] is None and cycle["probeRecoverySeconds"] is None,
                "unexpected lost-receipt probe")
        probe = 0
    require(recovered + probe <= duration + 1e-6, "recovery exceeds cycle")
    require(row["unconfirmedOld"] == prev["unconfirmedOld"] + (outcome == "old")
            and row["unconfirmedNew"] == prev["unconfirmedNew"] + (outcome == "new"),
            "incorrect lost-receipt counts")
    pair = cycle["scores"]
    require(isinstance(pair, list) and all(integer(x) for x in pair)
            and pair == score_pair(row["unconfirmedNew"]), "partial or stale two-row update")
    for key, sample in zip(PEAKS, ("handles", "peakRssBytes", "diskBytes")):
        value = cycle[sample]
        require(integer(value, 1) and row[key] == max(prev[key], value), f"inconsistent {key}")
    if row["platform"].startswith("Linux-"):
        require(cycle["peakRssBytes"] % 1024 == 0, "unaligned Linux peakRssBytes")
    require(row["slowestRecoverySeconds"] == max(prev["slowestRecoverySeconds"], recovered, probe)
            and row["longestCycleSeconds"] == max(prev["longestCycleSeconds"], duration),
            "inconsistent duration maxima")


def validate(row, previous):
    version = fields(row, previous)
    counts = COUNTS + PEAKS + (UNKNOWN if version == 2 else ())
    require(all(integer(row[k]) for k in counts), "invalid counters")
    elapsed = row["elapsedSeconds"]
    requested = row["requestedSeconds"]
    require(seconds(elapsed, 8 * DAY), "invalid elapsed time")
    if row["status"] == "fail":
        # A failed final attempt can have partial counts. Never accept it as a cycle.
        require(not row["completed24h"] and isinstance(row["error"], str) and row["error"],
                "invalid failure")
        return
    require(seconds(row["slowestRecoverySeconds"], 60) and seconds(row["longestCycleSeconds"], 180)
            and row["slowestRecoverySeconds"] <= row["longestCycleSeconds"], "invalid maxima")
    if version == 2:
        wall = row["wallSeconds"]
        require(seconds(wall, 8 * DAY) and abs(elapsed - wall) <= MAX_GAP
                and (not previous or wall >= previous["wallSeconds"]), "wall-clock discontinuity")
    passed = row["status"] == "pass"
    require(row["completed24h"] == (passed and elapsed >= requested >= DAY), "invalid 24h claim")
    keys = counts + DURATIONS
    if previous is None:
        require(all(row[k] == 0 for k in keys) and elapsed <= MAX_GAP and row.get("cycle") is None,
                "invalid initial record")
        return
    delta = elapsed - previous["elapsedSeconds"]
    if passed or row["status"] == "stopped":
        # A stop marker may appear partway through the pause after the last checked cycle.
        remaining = max(0, requested - previous["elapsedSeconds"])
        pause = 0 if passed else min(row["pauseSeconds"], remaining)
        require(0 <= delta <= pause + MAX_GAP and row["backups"] > 0
                and row.get("cycle") is None and all(row[k] == previous[k] for k in keys),
                "premature or inconsistent completion")
        if passed:
            require(elapsed >= requested and (version == 1 or remaining == 0),
                    "target not met in the final cycle")
        return
    require(previous["elapsedSeconds"] < requested and delta > 0, "invalid cycle time")
    seq = previous["backups"] + 1
    require(row["backups"] == seq and row["disconnects"] == seq * (1 + row.get("lostReceipt", False))
            and row["acknowledged"] == row["cancelled"] == seq * row["batch"],
            "lost, repeated or incomplete cycle")
    if version == 2:
        check_cycle(row, previous)
    else:
        allowance = row["pauseSeconds"] + MAX_GAP if seq > 1 else 60
        require(delta <= allowance + row["longestCycleSeconds"]
                and all(row[k] >= previous[k] and row[k] > 0 for k in PEAKS + DURATIONS),
                "inconsistent legacy cycle")


def verify(stream, expected_digest=None):
    previous = None
    line_number = 0
    failure = {}
    for line in iter(lambda: stream.readline(MAX_LINE + 1), b""):
        line_number += 1
        try:
            require(len(line) <= MAX_LINE and line.endswith(b"\n"), "oversized or truncated line")
            row = json.loads(line.decode("utf-8"), object_pairs_hook=unique)
            validate(row, previous)
            if row["status"] == "fail":
                failure = failure_details(row, previous)
            if expected_digest is not None:
                require(row["binarySha256"] == expected_digest, "binary digest mismatch")
        except (ValueError, OverflowError, RecursionError) as exc:
            raise ValueError(f"line {line_number}: {exc}") from exc
        previous = row
    require(previous is not None, "empty report")
    state = previous["status"]
    version = previous.get("schemaVersion", 1)
    return dict(status="incomplete" if state == "running" else state, schemaVersion=version,
                binaryChecked=expected_digest is not None, records=line_number, **failure,
                completed24h=version == 2 and state == "pass" and previous["completed24h"],
                **{k: previous[k] for k in ("elapsedSeconds", "requestedSeconds", "binarySha256",
                                           *COUNTS, *PEAKS, *DURATIONS, *UNKNOWN) if k in previous})


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--cli", type=Path, help="compare the candidate SHA-256 without executing it")
    parser.add_argument("--require-24h", action="store_true", help="require complete version 2 evidence")
    args = parser.parse_args(argv)
    try:
        expected = fingerprint(args.cli) if args.cli else None
        with args.report.open("rb") as stream:
            result = verify(stream, expected)
        if result["status"] == "pass" and args.require_24h and not result["completed24h"]:
            result["status"] = "insufficient"
        print(json.dumps(result, allow_nan=False))
    except (OSError, ValueError) as error:
        print(json.dumps(dict(status="invalid", completed24h=False, reason=str(error))), file=sys.stderr)
        return 1
    return {"pass": 0, "insufficient": 2, "stopped": STOPPED_EXIT}.get(result["status"], 1)


if __name__ == "__main__":
    raise SystemExit(main())
