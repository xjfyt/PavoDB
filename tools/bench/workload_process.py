"""Measure a single disposable worker process. No shell, wrappers or host changes."""
import os
from contextlib import ExitStack
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def windows_metrics(proc):
    """Query the worker handle while Popen still owns it, including after exit."""
    import ctypes as c
    from ctypes import wintypes as w

    class Io(c.Structure):
        _fields_ = [(field, c.c_ulonglong) for field in
                    ("reads", "writes", "other", "read", "written", "transferred")]

    class Memory(c.Structure):
        _fields_ = [("cb", w.DWORD), ("faults", w.DWORD)] + [
            (field, c.c_size_t) for field in ("peak", "working", "peakPaged", "paged",
                                             "peakNonpaged", "nonpaged", "pagefile", "peakPagefile")]

    handle = w.HANDLE(int(proc._handle))
    io, memory = Io(), Memory()
    memory.cb = c.sizeof(memory)
    if not c.WinDLL("kernel32", use_last_error=True).GetProcessIoCounters(handle, c.byref(io)):
        raise c.WinError(c.get_last_error())
    if not c.WinDLL("psapi", use_last_error=True).GetProcessMemoryInfo(
            handle, c.byref(memory), memory.cb):
        raise c.WinError(c.get_last_error())
    return {"peakRssBytes": memory.peak, "readBytes": io.read, "writeBytes": io.written,
            "ioSource": "GetProcessIoCounters transfer counts", "rssSource": "PeakWorkingSetSize"}


def windows_cpu(proc):
    """Read the final user and kernel counters before Popen releases the handle."""
    import ctypes as c
    from ctypes import wintypes as w

    times = [w.FILETIME() for _ in range(4)]
    if not c.WinDLL("kernel32", use_last_error=True).GetProcessTimes(
            w.HANDLE(int(proc._handle)), *(c.byref(value) for value in times)):
        raise c.WinError(c.get_last_error())

    def seconds(value):
        return ((value.dwHighDateTime << 32) | value.dwLowDateTime) / 10_000_000

    return dict(cpuSource="GetProcessTimes", userCpuSeconds=seconds(times[3]),
                systemCpuSeconds=seconds(times[2]))


def io_sample(path):
    raw = Path(path).read_bytes()
    values = {key.rstrip(":"): int(n) for key, n in
              (line.split() for line in raw.decode("ascii").splitlines())}
    return values, len(raw)


def io_metrics(counts, source):
    return {"ioSource": source, "readBytes": counts["rchar"], "writeBytes": counts["wchar"],
            "physicalReadBytes": counts["read_bytes"], "physicalWriteBytes": counts["write_bytes"],
            "cancelledWriteBytes": counts["cancelled_write_bytes"]}


def linux_metrics(proc, deadline):
    """Keep the exited process waitable until /proc I/O counters have been read."""
    flags = os.WEXITED | os.WNOHANG | os.WNOWAIT
    while os.waitid(os.P_PID, proc.pid, flags) is None:
        if time.monotonic() >= deadline:
            raise subprocess.TimeoutExpired(proc.args, 0)
        time.sleep(0.005)
    before = None
    try:
        values, _ = io_sample(f"/proc/{proc.pid}/io")
        io = io_metrics(values, "/proc/pid/io rchar,wchar")
    except (OSError, ValueError, KeyError) as error:
        # A non-root parent may no longer read /proc/PID/io for a zombie.
        # In this single-threaded driver wait4 transfers the child's counters
        # to the parent. Take two samples with no other intervening I/O.
        io = {"ioUnavailable": type(error).__name__}
        try:
            before, probe = io_sample("/proc/self/io")
        except (OSError, ValueError, KeyError):
            pass
    _, status, usage = os.wait4(proc.pid, 0)
    proc.returncode = os.waitstatus_to_exitcode(status)
    if before is not None:
        try:
            after, _ = io_sample("/proc/self/io")
            delta = {key: after[key] - value for key, value in before.items()}
            delta["rchar"] -= probe
            if min(delta["rchar"], delta["wchar"]) >= 0:
                io = io_metrics(delta, "/proc/self/io wait4 delta minus probe rchar")
        except (OSError, ValueError, KeyError):
            pass
    return dict(io, peakRssBytes=usage.ru_maxrss * 1024, rssSource="wait4 ru_maxrss",
                cpuSource="wait4", userCpuSeconds=usage.ru_utime, systemCpuSeconds=usage.ru_stime)


def execute(command, cwd, *, timeout=300, script="", env=None):
    """Return metrics and bytes even for a failed worker. Timeouts kill and reap it."""
    with ExitStack() as files:
        source, stdout, stderr = [
            files.enter_context(tempfile.TemporaryFile(dir=cwd)) for _ in range(3)]
        source.write(script.encode())
        source.seek(0)
        started = time.monotonic()
        metrics = {}
        with subprocess.Popen(list(map(str, command)), stdin=source, stdout=stdout,
                              stderr=stderr, cwd=cwd, env=env) as proc:
            try:
                if sys.platform.startswith("linux"):
                    metrics = linux_metrics(proc, started + timeout)
                else:
                    proc.wait(timeout=timeout)
                    if sys.platform == "win32":
                        metrics = windows_metrics(proc)
                        metrics.update(windows_cpu(proc))
                    else:
                        metrics = {"ioUnavailable": "no process counters on this platform"}
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
                metrics = {"timeoutSeconds": timeout}
            except BaseException:
                proc.kill()
                proc.wait()
                raise
            metrics.update(seconds=time.monotonic() - started, exit=proc.returncode)
        # Logical lengths at exit, including diagnostics beyond the returned prefix.
        sizes = {"stdin": os.fstat(source.fileno()).st_size,
                 "stdout": os.fstat(stdout.fileno()).st_size,
                 "stderr": os.fstat(stderr.fileno()).st_size}
        sizes["total"] = sum(sizes.values())
        metrics["streamFileBytes"] = sizes
        stdout.seek(0)
        stderr.seek(0)
        return metrics, stdout.read(), stderr.read(4096).decode(errors="replace")
