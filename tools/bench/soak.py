"""Single-host endurance drill on disposable v2 data. No user database accepted."""
import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import platform
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from pavodb import DiskSession
from check_disk_clients import ALL, POINT, seed
from workload_process import windows_metrics
from verify_soak import DAY, STOPPED_EXIT, check_pause, fingerprint, score_pair, validate


# Popen.kill uses TerminateProcess(..., 1) on Windows and SIGKILL on POSIX.
KILL_CODE = 1 if os.name == "nt" else -signal.SIGKILL


def stop_requested(marker):
    """Observe a dedicated marker without opening, replacing or removing it."""
    if marker is None:
        return False
    try:
        mode = marker.lstat().st_mode
    except FileNotFoundError:
        if not marker.parent.is_dir():
            raise ValueError("missing --stop-file directory")
        return False
    if not stat.S_ISREG(mode):
        raise ValueError("--stop-file must be a regular file")
    return True


def prepare_stop_file(marker, report):
    if marker is None:
        return None
    marker = marker.parent.resolve(strict=True) / marker.name
    if marker == report.resolve() or stop_requested(marker):
        raise ValueError("--stop-file must be absent and distinct from the report")
    return marker


def wait_for_stop(marker, delay, *, since=None):
    """Measure the pause from the recorded sample, including the report flush."""
    deadline = (time.perf_counter() if since is None else since) + delay
    while not stop_requested(marker):
        remaining = deadline - time.perf_counter()
        if remaining <= 0:
            return False
        time.sleep(remaining if marker is None else min(0.2, remaining))
    return True


def linux_peak_rss(status):
    # Linux may truncate the process name in the middle of a UTF-8 character.
    # Parse the counter as bytes so unrelated fields never need decoding.
    for line in status.splitlines():
        if line.startswith(b"VmHWM:"):
            fields = line.split()
            if len(fields) == 3 and fields[1].isdigit() and fields[2] == b"kB":
                return int(fields[1]) * 1024
            break
    raise RuntimeError("missing or invalid Linux VmHWM counter")


def sample(proc):
    if os.name == "nt":
        import ctypes as c
        from ctypes import wintypes as w
        count = w.DWORD()
        if not c.WinDLL("kernel32", use_last_error=True).GetProcessHandleCount(
                w.HANDLE(int(proc._handle)), c.byref(count)):
            raise c.WinError(c.get_last_error())
        return count.value, windows_metrics(proc)["peakRssBytes"]
    root = Path("/proc") / str(proc.pid)
    peak = linux_peak_rss((root / "status").read_bytes())
    return len(list((root / "fd").iterdir())), peak


def verify(db, expected, scores, *, allow_change=False):
    rows = db.query(ALL, page_size=2).rows
    audits = db.info()["audits"]
    if type(audits) is not int or audits != 1:
        raise RuntimeError("repeated or missing audit")
    candidates = (scores, scores + 1) if allow_change else (scores,)
    for index in candidates:
        pair = score_pair(index)
        want = [[1, "甲🦚", expected, True], [2, "B", pair[0], False], [3, "C", pair[1], None]]
        if json.dumps(rows) == json.dumps(want):
            return index
    raise RuntimeError("incomplete graph or mixed lost-receipt update")


def verify_reader(cli, path, expected, scores, *, allow_change=False):
    with DiskSession(path, cli=cli) as db:
        # close() clears db._proc and can force a stalled reader to exit.
        proc = db._proc
        actual = verify(db, expected, scores, allow_change=allow_change)
    if proc.returncode != 0:
        raise RuntimeError(f"unexpected reader exit: {proc.returncode}")
    return actual


def interrupt(proc):
    if proc.poll() is not None:
        raise RuntimeError("unexpected early exit")
    proc.kill()
    # Popen.kill can discover that the worker died between poll and kill.
    if proc.returncode is not None:
        raise RuntimeError(f"worker exited before interruption: {proc.returncode}")
    code = proc.wait(timeout=10)
    if code != KILL_CODE:
        raise RuntimeError(f"unexpected interrupted worker exit: {code}")


def lose_receipt(cli, path, expected, scores, cycle):
    # A separate two-record write. One small frame to an idle pipe, with
    # no read of stdout. Even a fully buffered reply remains unobserved.
    with DiskSession(path, cli=cli, write=True) as db:
        verify(db, expected, scores)
        proc = db._proc
        cycle["probePid"] = proc.pid
        updates = [{"key": k, "value": v} for k, v in enumerate(score_pair(scores + 1), 2)]
        data = json.dumps(dict(op="set", label="V", field="score", updates=updates)).encode() + b"\n"
        db._watchdog.arm(proc, 10)
        try:
            proc.stdin.write(data)
            proc.stdin.flush()
        finally:
            expired = db._watchdog.disarm()
        if expired:
            raise TimeoutError("stalled lost-receipt write")
        if cycle["sequence"] % 2 == 0:
            time.sleep(0.005)
        interrupt(proc)
        db._dispose()  # interrupt already checked the intentionally abnormal exit.


def exercise(cli, path, count, expected, stats, cycle):
    scores = stats["unconfirmedNew"]

    def recover(*, probe=False):
        started = time.perf_counter()
        try:
            # A writable open performs redb recovery before the read-only audit.
            subprocess.run([cli, "--existing", path, "-c", "MATCH (n:V) RETURN n.id"],
                           check=True, timeout=60, stdout=subprocess.DEVNULL)
            actual = verify_reader(cli, path, expected, scores, allow_change=probe)
        finally:
            took = time.perf_counter() - started
            cycle["probeRecoverySeconds" if probe else "recoverySeconds"] = took
            stats["slowestRecoverySeconds"] = max(stats["slowestRecoverySeconds"], took)
        if took > 60:
            raise RuntimeError("recovery exceeded target")
        return actual

    with DiskSession(path, cli=cli, write=True) as db:
        cycle["writerPid"] = db._proc.pid
        verify(db, expected, scores)
        for _ in range(count):
            with db.pages(ALL, page_size=1) as pages:
                if json.dumps(next(pages).rows) != json.dumps([[1, "甲🦚", expected, True]]):
                    raise RuntimeError("wrong head before cancellation")
            stats["cancelled"] += 1
            db.pin()
            changed = db.set("V", "score", [{"key": 1, "value": expected - 1}])
            if type(changed["changed"]) is not int or changed["changed"] != 1:
                raise RuntimeError("bad receipt")
            stats["acknowledged"] += 1
            if json.dumps(db.query(POINT, {"id": 1}, pinned=True).rows) != json.dumps([[expected]]):
                raise RuntimeError("bad snapshot")
            db.unpin()
            expected -= 1
            verify(db, expected, scores)
            handles, peak = sample(db._proc)
            if not handles or not peak:
                raise RuntimeError("missing writer process metrics")
            cycle["handles"] = max(cycle["handles"], handles)
            cycle["peakRssBytes"] = max(cycle["peakRssBytes"], peak)
        # Disconnect with an unread continuation after a confirmed write.
        pending = db._send("query", query=ALL, batchRows=1)
        if (pending["type"] != "batch"
                or json.dumps(pending["rows"]) != json.dumps([[1, "甲🦚", expected, True]])):
            raise RuntimeError("missing pending batch")
        interrupt(db._proc)
        db._dispose()  # No idle EOF handshake after a simulated disconnect.
    stats["disconnects"] += 1
    recover()
    if stats["lostReceipt"]:
        lose_receipt(cli, path, expected, scores, cycle)
        stats["disconnects"] += 1
        actual = recover(probe=True)
        if actual == scores:
            cycle["outcome"] = "old"
            stats["unconfirmedOld"] += 1
        else:
            cycle["outcome"] = "new"
            stats["unconfirmedNew"] += 1
        scores = actual
    with tempfile.TemporaryDirectory(dir=path.parent) as d:
        backup = Path(d) / "backup.pavo"
        shutil.copyfile(path, backup)
        verify_reader(cli, backup, expected, scores)
        stats["backups"] += 1
        cycle["diskBytes"] = path.stat().st_size + backup.stat().st_size
    cycle.update(verifiedScore=expected, scores=score_pair(scores))
    stats["maxDiskBytes"] = max(stats["maxDiskBytes"], cycle["diskBytes"])
    stats["maxHandles"] = max(stats["maxHandles"], cycle["handles"])
    stats["maxPeakRssBytes"] = max(stats["maxPeakRssBytes"], cycle["peakRssBytes"])
    return expected


def run(cli, report, seconds, batch, pause, lost_receipt=False, *, stop_file=None):
    marker = prepare_stop_file(stop_file, report)
    stats = dict(status="running", platform=platform.platform(), schemaVersion=2, driverPid=os.getpid(),
                 runId=uuid.uuid4().hex, lostReceipt=lost_receipt, unconfirmedOld=0, unconfirmedNew=0,
                 cycle=None, binarySha256=fingerprint(cli), requestedSeconds=seconds,
                 batch=batch, pauseSeconds=pause, elapsedSeconds=0, maxHandles=0, maxDiskBytes=0,
                 maxPeakRssBytes=0, acknowledged=0, cancelled=0, disconnects=0, backups=0,
                 slowestRecoverySeconds=0, completed24h=False, longestCycleSeconds=0)
    with report.open("x", encoding="utf-8") as out:
        stats["started"] = datetime.now(timezone.utc).isoformat()
        wall, start = time.time(), time.perf_counter()
        previous = None

        def record():
            nonlocal previous
            stats["elapsedSeconds"] = time.perf_counter() - start
            stats["wallSeconds"] = time.time() - wall
            if stats["cycle"] is not None:
                duration = stats["elapsedSeconds"] - stats["cycle"]["startedSeconds"]
                stats["longestCycleSeconds"] = max(stats["longestCycleSeconds"], duration)
            if stats["status"] != "fail":
                validate(stats, previous)
            print(json.dumps(stats, allow_nan=False), file=out, flush=True)
            previous = stats.copy()

        record()
        try:
            with tempfile.TemporaryDirectory(prefix="pavo-soak-") as root:
                path = Path(root) / "source.pavo"
                seed(cli, path)
                value = 2**63 - 1
                while True:
                    cycle = dict(sequence=stats["backups"] + 1, startedSeconds=time.perf_counter() - start,
                                 handles=0, peakRssBytes=0, probePid=None, probeRecoverySeconds=None,
                                 outcome=None)
                    stats["cycle"] = cycle
                    # Preserve the late start for diagnosis without issuing
                    # another transaction once the time bound is already lost.
                    check_pause(cycle, previous)
                    value = exercise(cli, path, batch, value, stats, cycle)
                    if fingerprint(cli) != stats["binarySha256"]:
                        raise RuntimeError("binary changed")
                    record()
                    stats["cycle"] = None
                    remaining = seconds - stats["elapsedSeconds"]
                    stopped = wait_for_stop(marker, min(pause, remaining),
                                            since=start + stats["elapsedSeconds"])
                    if stopped or remaining <= 0:
                        break
            if stopped or stop_requested(marker):
                if fingerprint(cli) != stats["binarySha256"]:
                    raise RuntimeError("binary changed")
                stats.update(status="stopped", stopReason="stop-file")
            else:
                stats.update(status="pass", completed24h=seconds >= DAY)
            record()
        except BaseException as e:
            # Preserve any partial attempt for diagnosis, never as a successful cycle.
            stats.pop("stopReason", None)
            stats.update(status="fail", completed24h=False, error=type(e).__name__)
            record()
            raise
    return stats


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, required=True)
    p.add_argument("--report", type=Path, required=True, help="new JSONL file")
    p.add_argument("--stop-file", type=Path, help="create this new file to stop after a cycle (exit 3)")
    p.add_argument("--seconds", type=int, default=86400)
    p.add_argument("--batch", type=int, default=32)
    p.add_argument("--pause", type=float, default=30)
    p.add_argument("--lost-receipt", action="store_true",
                   help="also interrupt a two-row write without consuming its reply in each cycle")
    args = p.parse_args(argv)
    if not (0 < args.seconds <= 604800 and 1 <= args.batch <= 1024 and
            math.isfinite(args.pause) and 0 <= args.pause <= 60):
        p.error("invalid duration or load")
    try:
        result = run(args.cli.resolve(), args.report, args.seconds, args.batch, args.pause,
                     args.lost_receipt, stop_file=args.stop_file)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, allow_nan=False))
    return {"pass": 0, "stopped": STOPPED_EXIT}.get(result["status"], 1)


if __name__ == "__main__":
    raise SystemExit(main())
