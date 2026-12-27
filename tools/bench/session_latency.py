"""Measure P1 request-to-terminal latency over pipes on a checked private K0 copy."""
import argparse
from collections import Counter, defaultdict
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import threading
import time

from bench import Failure, fingerprint, require
import disk_session
from limit_worker import install
from result_json import read_object
from workload import SUFFIX, TARGET, revision, state
import workload_process as meter
from workload_report import P1_FRAME_BYTES, SIZES, check_session_terminal, exact, signature


FRAME = P1_FRAME_BYTES
TOTAL = 2 * 1024**2
ALLOCATION_SOURCE = {"Linux": "stat.st_blocks * 512", "Windows": "FILE_STANDARD_INFO.AllocationSize"}


def linux_sizes(path):
    info = path.stat()
    blocks = getattr(info, "st_blocks", None)
    require(type(blocks) is int and 0 <= blocks < 2**64 // 512, "invalid stat.st_blocks")
    return info.st_size, blocks * 512  # st_blksize is the preferred I/O size, not this unit.


def windows_reader():
    """Read EOF and filesystem allocation on one metadata handle per sample."""
    import ctypes as c
    from ctypes import wintypes as w

    class Standard(c.Structure):
        _fields_ = [("AllocationSize", c.c_int64), ("EndOfFile", c.c_int64),
                    ("NumberOfLinks", w.DWORD), ("DeletePending", w.BYTE), ("Directory", w.BYTE)]

    api = c.WinDLL("kernel32", use_last_error=True)
    api.CreateFileW.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID, w.DWORD, w.DWORD, w.HANDLE]
    api.CreateFileW.restype = w.HANDLE
    api.GetFileInformationByHandleEx.argtypes = [w.HANDLE, c.c_int, w.LPVOID, w.DWORD]
    api.CloseHandle.argtypes = [w.HANDLE]
    api.GetFileInformationByHandleEx.restype = api.CloseHandle.restype = w.BOOL

    def read(path):
        # FILE_READ_ATTRIBUTES, share read/write/delete, OPEN_EXISTING.
        handle = api.CreateFileW(str(path), 0x80, 7, None, 3, 0, None)
        if handle == c.c_void_p(-1).value:
            raise c.WinError(c.get_last_error())
        try:
            info = Standard()
            # FileStandardInfo (1) also reports allocation for ordinary files,
            # where GetCompressedFileSizeW can return the logical length.
            if not api.GetFileInformationByHandleEx(handle, 1, c.byref(info), c.sizeof(info)):
                raise c.WinError(c.get_last_error())
            require(not info.Directory and info.AllocationSize >= 0, "invalid FILE_STANDARD_INFO")
            return info.EndOfFile, info.AllocationSize
        finally:
            if not api.CloseHandle(handle):
                raise c.WinError(c.get_last_error())

    return read


def sample_file(database, report, reader, *, closed=False):
    # Allocation is an instantaneous filesystem observation. It can be above or
    # below EOF, and does not measure device writes or exclusive physical space.
    if reader is None:
        size = database.stat().st_size
    else:
        size, allocated = reader(database)
        observation = report["allocation"]
        if closed:
            exact(len(observation["samplesBytes"]), 101, "write allocation samples")
            observation["closedBytes"] = allocated
        else:
            observation["samplesBytes"].append(allocated)
    if closed:
        report["closedFileBytes"] = size
    else:
        require(size > 0, "missing database length")
        report.setdefault("fileBytes", []).append(size)


def build_plan(spec, pin_writes):
    """Hold revision zero for N commits. Preserve every write and point lookup."""
    require(type(pin_writes) is int and 0 <= pin_writes <= 100, "invalid pin duration")
    original = list(disk_session.requests(spec))
    if pin_writes == 100:
        return original
    op, (request, batches, terminal) = original[-2]
    require(op == "unpin", "missing P1 release")
    release = (op, (request, batches, dict(terminal, revision=pin_writes)))
    result = []
    writes = 0
    for i, (kind, item) in enumerate(original):
        if kind == "unpin":
            continue
        if kind == "write":
            writes += 1
        if kind == "old" and writes > pin_writes:
            # Once released, read the current value twice for the same key.
            next_kind, item = original[i + 1]
            require(next_kind == "fresh", "missing current point")
            kind = "released"
        result.append((kind, item))
        if (kind == "pin" and pin_writes == 0) or (kind == "old" and writes == pin_writes):
            result.append(release)
    return result


def summarize(kinds, durations):
    require(len(kinds) == len(durations) > 0, "missing latency samples")
    groups = defaultdict(list)
    for i, (kind, ns) in enumerate(zip(kinds, durations)):
        require(type(ns) is int and ns > 0, "invalid response time")
        groups["firstInfo" if i == 0 and kind == "info" else kind].append(ns)
    stats = {}
    for kind, values in groups.items():
        values.sort()
        n = len(values)
        stats[kind] = dict(count=n, total=sum(values), max=values[-1])
        for rank in (50, 95, 99):
            stats[kind][f"p{rank}"] = values[(rank * n + 99) // 100 - 1]
    return stats


def verify_final(report, final):
    # The original replay expects all info fields except revision to be stable.
    # For a cached session the terminal counters must also reflect every lookup.
    expected = dict(report["initial"], revision=100)
    if report["statementCache"]:
        empty = dict(entries=0, bytes=0, hits=0, misses=0, skipped=0, evictions=0,
                     maxEntries=16, maxBytes=2**20)
        exact(expected.get("statementCache"), empty, "initial cache")
        stats = final.get("statementCache")
        size = stats.get("bytes") if isinstance(stats, dict) else None
        require(type(size) is int and 0 < size <= empty["maxBytes"], "invalid cache size")
        expected["statementCache"] = dict(empty, entries=2, bytes=size, hits=1301, misses=2)
    else:
        require("statementCache" not in expected, "unexpected cache")
    exact(final, expected, "final info")
    report["final"] = final
    report["verified"]["info"] += 1
    report["remaining"] -= 1


def exchange(stdin, stdout, plan, report, *, database=None, reader=None):
    labels = [kind for kind, _ in plan]
    require(len(labels) == 1407 and labels.count("write") == 100, "unexpected P1 workload")
    report.update(labels=labels, responseNs=[], planned=Counter(labels), verified=Counter(),
                  remaining=len(plan))
    sent, raw = bytearray(), bytearray()
    for i, item in enumerate(plan):
        kind, (_, batches, terminal) = item
        frames = [(json.dumps(r, separators=(",", ":")) + "\n").encode()
                  for r in disk_session.transcript([item])]
        sent.extend(b"".join(frames))
        require(len(sent) <= TOTAL, "input exceeds P1 limit")
        start = time.perf_counter_ns()
        for j, request in enumerate(frames):
            stdin.write(request)
            stdin.flush()
            line = stdout.readline(FRAME + 1)
            if j == len(batches):
                # Include batch processing, ACKs, pipe transfer and scheduling,
                # but stop before decoding the terminal or checking its values.
                elapsed = time.perf_counter_ns() - start
            require(len(line) <= FRAME and line.endswith(b"\n"), f"missing or large frame {i}")
            require(len(raw) + len(line) <= TOTAL, "output exceeds P1 limit")
            raw.extend(line)
            frame = read_object(line)
            expected = "batch" if j < len(batches) else terminal["type"]
            require(frame.get("type") == expected, f"unexpected frame {i} ({kind})")
        report["responseNs"].append(elapsed)
        # Keep both observations outside the request-to-receipt interval.
        if database is not None and (i == 0 or kind == "write"):
            sample_file(database, report, reader)
    report["inputSha256"] = hashlib.sha256(sent).hexdigest()
    try:
        disk_session.validate(plan[:-1], raw[:-len(line)], report)
        verify_final(report, frame)
    finally:
        report["outputSha256"] = hashlib.sha256(raw).hexdigest()
    exact(report["verified"], report["planned"], "operation counts")
    exact(report["remaining"], 0, "remaining operations")
    report["latencyNs"] = summarize(labels, report["responseNs"])


def measure(command, cwd, plan, report, timeout):
    reader = None
    if "allocation" in report:
        reader = windows_reader() if sys.platform == "win32" else linux_sizes
    start = time.perf_counter_ns()
    deadline = time.monotonic() + timeout
    # A worker producing diagnostics must not fill a pipe while we await stdout.
    with tempfile.TemporaryFile(dir=cwd) as errors, \
            subprocess.Popen(command, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=errors) as proc:
        expired = threading.Event()

        def interrupt():
            expired.set()
            proc.kill()

        try:
            timer = threading.Timer(max(0, deadline - time.monotonic()), interrupt)
            timer.start()
            try:
                database = Path(cwd) / "clone.pavo"
                exchange(proc.stdin, proc.stdout, plan, report, database=database, reader=reader)
                proc.stdin.close()
                require(not proc.stdout.read(1), "trailing response")
            finally:
                timer.cancel()
                timer.join()
                if expired.is_set():
                    raise subprocess.TimeoutExpired(command, timeout)
            # No polling or background reaping before Linux wait4.
            if sys.platform.startswith("linux"):
                metrics = meter.linux_metrics(proc, deadline)
            else:
                proc.wait(timeout=max(0, deadline - time.monotonic()))
                metrics = dict(meter.windows_metrics(proc), **meter.windows_cpu(proc))
            elapsed = time.perf_counter_ns() - start
            report["process"] = dict(metrics, exit=proc.returncode, elapsedNs=elapsed)
            exact(proc.returncode, 0, "worker exit")
            require(errors.seek(0, 2) == 0, "unexpected diagnostics")
            exact(len(report["fileBytes"]), 101, "write length samples")
            sample_file(database, report, reader, closed=True)
            require(0 < metrics["peakRssBytes"] <= 128 * 2**20, "invalid peak RSS")
            require(sum(report["responseNs"]) <= elapsed, "impossible response times")
        except BaseException:
            if proc.returncode is None:
                proc.kill()
                proc.wait()
            raise


def mark_sparse(copy):
    """Opt in on a new, private Windows clone only. Never modify a fixture."""
    require(sys.platform == "win32", "sparse copy requires Windows")
    before = copy.lstat()
    require(copy.name == "clone.pavo" and stat.S_ISREG(before.st_mode)
            and before.st_nlink == 1 and not before.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT,
            "expected a private regular clone")
    system = Path(os.environ["SystemRoot"]) / "System32"
    require(system.is_absolute(), "missing Windows system directory")
    subprocess.run([system / "fsutil.exe", "sparse", "setflag", copy], cwd=system,
                   stdin=subprocess.DEVNULL, capture_output=True, timeout=30, check=True)
    after = copy.lstat()
    require(os.path.samestat(before, after) and stat.S_ISREG(after.st_mode)
            and after.st_nlink == 1 and not after.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
            and after.st_file_attributes & stat.FILE_ATTRIBUTE_SPARSE_FILE,
            "cannot confirm sparse clone")


def reopen_script():
    frames = [dict(op="info")]
    for key in (1, 2, 3):
        frames.append(dict(op="query", query=disk_session.POINT, params={"id": key}))
        frames.append(dict(op="next"))
    return "".join(json.dumps(f, separators=(",", ":")) + "\n" for f in frames)


def reopen_frames(initial, *, writes=100):
    """Required info fields followed by the three exact batch and terminal pairs."""
    require(type(writes) is int and 0 <= writes <= 101, "invalid reopen write count")
    info = {k: initial[k] for k in ("nodes", "edges", "logicalBytes")}
    info.update(type="done", writable=False, hasIndexes=True, audits=1,
                pinnedRevision=None, revision=0)
    expected = [info]
    for key in (1, 2, 3):
        score = 1_000_000 + key + (writes if key <= 2 else 0)
        expected.append(dict(type="batch", columns=["id", "score"], rows=[[key, score]]))
        expected.append(dict(type="done", revision=0))
    return expected


def reopen(cli, database, initial, timeout, *, writes=100):
    """Recheck the durable values on a fresh, read-only handle outside the timer."""
    expected = reopen_frames(initial, writes=writes)
    before = fingerprint(database)
    command = [cli, "--disk-session", database, "--max-graph-bytes", "4294967296"]
    process, raw, error = meter.execute(command, database.parent, script=reopen_script(), timeout=timeout)
    require("timeoutSeconds" not in process and process["exit"] == 0, "read-only reopen failed")
    require(not error and process["streamFileBytes"]["stderr"] == 0, "diagnostics on reopen")
    require(0 < process["peakRssBytes"] <= 128 * 2**20, "invalid reopen peak RSS")
    lines = raw.split(b"\n")
    require(len(lines) == len(expected) + 1 and lines[-1] == b""
            and all(0 < len(s) < FRAME for s in lines[:-1]),
            "unexpected reopen frames")
    info = read_object(lines[0])
    check_session_terminal("info", info, expected[0])
    for i, frame in enumerate(expected[1:], 1):
        exact(read_object(lines[i]), frame, f"reopen response {i}")
    exact(fingerprint(database), before, "file changed on read-only reopen")
    return dict(fileSha256=before, outputSha256=hashlib.sha256(raw).hexdigest(),
                process=process, verifiedNodes=3)


@contextmanager
def private_copy(args, spec, report):
    """Yield the CLI and a disposable clone. The process limit lasts for the driver."""
    cli = args.cli.resolve(strict=True)
    root = args.workspace.resolve(strict=True)
    source = root / "graph.pavo"
    marker = root / ("workload-rebuilt.json" if args.scale == "large" else "workload-input.json")
    before = state(source, spec)
    require(marker.is_file() and not marker.is_symlink() and marker.stat().st_size <= FRAME,
            "invalid fixture marker")
    exact(read_object(marker.read_bytes()), before, "fixture")
    report.update(fixture=before, cliSha256=fingerprint(cli), markerSha256=fingerprint(marker),
                  limitBytes=128 * 2**20, sparseCopy=args.windows_sparse_copy)
    report["limitContext"] = install(report["limitBytes"])
    try:
        with tempfile.TemporaryDirectory(dir=root, prefix="latency-") as tmp:
            db = Path(tmp) / "clone.pavo"
            shutil.copyfile(source, db)
            if args.windows_sparse_copy:
                mark_sparse(db)
            exact(state(db, spec), before, "private copy")
            yield cli, db
            if args.windows_sparse_copy:
                require(db.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_SPARSE_FILE,
                        "sparse attribute lost")
    finally:
        report["sourceUnchanged"] = state(source, spec) == before
        report["markerUnchanged"] = fingerprint(marker) == report["markerSha256"]
        report["cliUnchanged"] = fingerprint(cli) == report["cliSha256"]
        require(report["sourceUnchanged"] and report["markerUnchanged"] and report["cliUnchanged"],
                "fixture, marker or CLI changed")


def run(args, report):
    spec = signature(args.scale, args.distribution)
    if getattr(args, "observe_allocation", False):
        report["allocation"] = dict(source=ALLOCATION_SOURCE[report["os"]], samplesBytes=[])
    report.update(statementCache=args.statement_cache, pinWrites=args.pin_writes,
                  verifyReopen=args.verify_reopen or args.windows_sparse_copy)
    with private_copy(args, spec, report) as (cli, db):
        cmd = [cli, "--disk-session", db, "--write", "--max-graph-bytes", "4294967296"]
        if args.statement_cache:
            cmd.append("--statement-cache")
        measure(cmd, db.parent, build_plan(spec, args.pin_writes), report, args.timeout)
        if report["verifyReopen"]:
            report["reopen"] = reopen(cli, db, report["initial"], args.timeout)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=TARGET / ("pavo" + SUFFIX))
    parser.add_argument("--workspace", type=Path, required=True)
    parser.add_argument("--scale", choices=SIZES, required=True)
    parser.add_argument("--distribution", choices=("uniform", "long-tail"), required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--revision", help="full source commit, defaults to HEAD")
    parser.add_argument("--statement-cache", action="store_true")
    parser.add_argument("--pin-writes", type=int, default=100, metavar="N",
                        help="release snapshot after N writes (0..100, default 100)")
    parser.add_argument("--verify-reopen", action="store_true",
                        help="check both updated keys and one control after a read-only reopen")
    parser.add_argument("--windows-sparse-copy", action="store_true",
                        help="mark the private Windows clone sparse, then also verify the reopen")
    parser.add_argument("--observe-allocation", action="store_true",
                        help="sample filesystem allocation after initial info, each write and close. "
                             "Sampling adds work between timed requests and excludes device I/O counts")
    parser.add_argument("--timeout", type=int, default=900, help="whole CLI session in seconds")
    args = parser.parse_args(argv)
    if args.windows_sparse_copy and sys.platform != "win32":
        parser.error("--windows-sparse-copy requires Windows")
    if not 0 <= args.pin_writes <= 100:
        parser.error("--pin-writes must be 0..100")
    commit = args.revision or revision()
    if not re.fullmatch("[a-f0-9]{40}", commit or "") or not 1 <= args.timeout <= 86400:
        parser.error("expected a full source revision and timeout of 1..86400 seconds")
    report = dict(status="FAIL", revision=commit, utc=datetime.now(timezone.utc).isoformat(),
                  os=platform.system(), arch=platform.machine(), timeoutSeconds=args.timeout,
                  clock=vars(time.get_clock_info("perf_counter")),
                  driverSha256=fingerprint(Path(__file__)),
                  planSha256=fingerprint(Path(disk_session.__file__)),
                  meterSha256=fingerprint(Path(meter.__file__)))
    try:
        with args.report.open("x", encoding="utf-8") as output:
            try:
                run(args, report)
                report["status"] = "PASS"
            except (Failure, OSError, ValueError, TypeError, RuntimeError, KeyError, OverflowError,
                    subprocess.SubprocessError) as error:
                report["error"] = f"{type(error).__name__}: {error}"
            json.dump(report, output, allow_nan=False)
    except OSError as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print(report["status"], report.get("error", ""))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
