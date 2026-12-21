"""Single-host endurance drill on disposable v2 data. No user database accepted."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "python"))
from pavodb import DiskSession
from check_disk_clients import ALL, POINT, seed
from workload_process import windows_metrics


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
    peak = next(row for row in (root / "status").read_text().splitlines() if row.startswith("VmHWM:"))
    return len(list((root / "fd").iterdir())), int(peak.split()[1]) * 1024


def verify(db, expected):
    rows = db.query(ALL, page_size=2).rows
    want = [[1, "甲🦚", expected, True], [2, "B", 42, False], [3, "C", 30, None]]
    if rows != want or db.info()["audits"] != 1:
        raise RuntimeError("incomplete graph or repeated audit")


def exercise(cli, path, count, expected, stats):
    with DiskSession(path, cli=cli, write=True) as db:
        verify(db, expected)
        for _ in range(count):
            with db.pages(ALL, page_size=1) as pages:
                if next(pages).rows[0][2] != expected:
                    raise RuntimeError("wrong head before cancellation")
            stats["cancelled"] += 1
            db.pin()
            changed = db.set("V", "score", [{"key": 1, "value": expected - 1}])
            if changed["changed"] != 1 or db.query(POINT, {"id": 1}, pinned=True).rows != [[expected]]:
                raise RuntimeError("bad receipt or snapshot")
            stats["acknowledged"] += 1
            db.unpin()
            expected -= 1
            verify(db, expected)
            handles, peak = sample(db._proc)
            stats["maxHandles"] = max(stats["maxHandles"], handles)
            stats["maxPeakRssBytes"] = max(stats["maxPeakRssBytes"], peak)
        # Disconnect with an unread continuation after a confirmed write.
        if db._send("query", query=ALL, batchRows=1)["type"] != "batch":
            raise RuntimeError("missing pending batch")
        db._proc.kill()
        db._proc.wait(timeout=10)
    stats["disconnects"] += 1
    started = time.monotonic()
    # A full writable open performs redb recovery before the read-only audit.
    subprocess.run([cli, "--existing", path, "-c", "MATCH (n:V) RETURN n.id"],
                   check=True, timeout=60, stdout=subprocess.DEVNULL)
    with DiskSession(path, cli=cli) as reopened:
        verify(reopened, expected)
    took = time.monotonic() - started
    stats["slowestRecoverySeconds"] = max(stats["slowestRecoverySeconds"], took)
    if took > 60:
        raise RuntimeError("recovery exceeded target")
    with tempfile.TemporaryDirectory(dir=path.parent) as d:
        backup = Path(d) / "backup.pavo"
        shutil.copyfile(path, backup)
        with DiskSession(backup, cli=cli) as copy:
            verify(copy, expected)
        stats["backups"] += 1
        usage = path.stat().st_size + backup.stat().st_size
        stats["maxDiskBytes"] = max(stats["maxDiskBytes"], usage)
    return expected


def run(cli, report, seconds, batch, pause):
    start = time.monotonic()
    stats = dict(status="running", platform=platform.platform(), started=datetime.now(timezone.utc).isoformat(),
                 binarySha256=hashlib.sha256(cli.read_bytes()).hexdigest(), requestedSeconds=seconds,
                 batch=batch, pauseSeconds=pause, elapsedSeconds=0, maxHandles=0, maxDiskBytes=0,
                 maxPeakRssBytes=0, acknowledged=0, cancelled=0, disconnects=0, backups=0,
                 slowestRecoverySeconds=0, completed24h=False, longestCycleSeconds=0)
    with report.open("x", encoding="utf-8") as out:
        def record():
            stats["elapsedSeconds"] = time.monotonic() - start
            print(json.dumps(stats), file=out, flush=True)
        record()
        try:
            with tempfile.TemporaryDirectory(prefix="pavo-soak-") as root:
                path = Path(root) / "source.pavo"
                seed(cli, path)
                value = 2**63 - 1
                while True:
                    cycle = time.monotonic()
                    value = exercise(cli, path, batch, value, stats)
                    stats["longestCycleSeconds"] = max(stats["longestCycleSeconds"], time.monotonic() - cycle)
                    record()
                    remaining = seconds - (time.monotonic() - start)
                    if remaining <= 0:
                        break
                    time.sleep(min(pause, remaining))
            if stats["longestCycleSeconds"] > 180 or hashlib.sha256(cli.read_bytes()).hexdigest() != stats["binarySha256"]:
                raise RuntimeError("unexpected pause or binary changed")
            stats.update(status="pass", completed24h=seconds >= 86400)
        except BaseException as e:
            stats.update(status="fail", error=type(e).__name__)
            raise
        finally:
            record()
    return stats


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, required=True)
    p.add_argument("--report", type=Path, required=True, help="new JSONL file")
    p.add_argument("--seconds", type=int, default=86400)
    p.add_argument("--batch", type=int, default=32)
    p.add_argument("--pause", type=float, default=30)
    args = p.parse_args()
    if not (0 < args.seconds <= 604800 and 1 <= args.batch <= 1024 and
            math.isfinite(args.pause) and 0 <= args.pause <= 60):
        p.error("invalid duration or load")
    print(json.dumps(run(args.cli.resolve(), args.report, args.seconds, args.batch, args.pause)))
