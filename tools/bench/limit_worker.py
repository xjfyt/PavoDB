"""Run a single benchmark driver with an inherited, per-process memory limit."""
import argparse
import os
from pathlib import Path
import runpy
import sys


def windows_limit(amount):
    import ctypes as c
    from ctypes import wintypes as w

    class Basic(c.Structure):
        _fields_ = [
            ("perProcessTime", c.c_int64), ("perJobTime", c.c_int64), ("flags", w.DWORD),
            ("minWS", c.c_size_t), ("maxWS", c.c_size_t), ("activeCount", w.DWORD),
            ("affinity", c.c_size_t), ("priority", w.DWORD), ("scheduling", w.DWORD),
        ]

    class Extended(c.Structure):
        _fields_ = [("basic", Basic), ("io", c.c_uint64 * 6), ("process", c.c_size_t),
                    ("job", c.c_size_t), ("peakProcess", c.c_size_t), ("peakJob", c.c_size_t)]

    lib = c.WinDLL("kernel32", use_last_error=True)
    lib.CreateJobObjectW.argtypes = [w.LPVOID, w.LPCWSTR]
    lib.CreateJobObjectW.restype = lib.GetCurrentProcess.restype = w.HANDLE
    lib.SetInformationJobObject.argtypes = [w.HANDLE, c.c_int, w.LPVOID, w.DWORD]
    lib.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
    lib.QueryInformationJobObject.argtypes = [w.HANDLE, c.c_int, w.LPVOID, w.DWORD, w.LPVOID]
    handle = lib.CreateJobObjectW(None, None)
    info = Extended()
    info.basic.flags = 0x100  # JOB_OBJECT_LIMIT_PROCESS_MEMORY
    info.process = amount
    # The unnamed job lives exactly as long as this one-shot driver and its
    # processes. Attach before spawning any worker so no unbounded race exists.
    if (not handle or not lib.SetInformationJobObject(handle, 9, c.byref(info), c.sizeof(info))
            or not lib.AssignProcessToJobObject(handle, lib.GetCurrentProcess())):
        raise c.WinError(c.get_last_error())
    check = Extended()
    if not lib.QueryInformationJobObject(handle, 9, c.byref(check), c.sizeof(check), None):
        raise c.WinError(c.get_last_error())
    if check.process != amount or not check.basic.flags & 0x100:
        raise RuntimeError("per-process Windows job limit was not installed")
    return "Windows Job Object process committed memory"


def install(amount):
    if not 128 * 2**20 <= amount <= 64 * 2**30 or sys.maxsize < 2**32:
        raise ValueError("limit must be 128..65536 MiB on 64-bit Python")
    if os.name == "nt":
        return windows_limit(amount)
    if sys.platform.startswith("linux"):
        import resource
        resource.setrlimit(resource.RLIMIT_AS, (amount, amount))
        if resource.getrlimit(resource.RLIMIT_AS) != (amount, amount):
            raise RuntimeError("RLIMIT_AS was not installed")
        return "Linux RLIMIT_AS virtual address space"
    raise RuntimeError("only Windows and Linux have benchmark limits here")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mib", type=int)
    parser.add_argument("driver", choices=("workload", "property_indexes", "knowledge"))
    parser.add_argument("options", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if any(o.split("=")[0] in ("--external-limit-bytes", "--limit-context") for o in args.options):
        parser.error("this wrapper records the limit and its context")
    amount = args.mib * 2**20
    source = install(amount)
    print(f"{source}: {amount} bytes per process", file=sys.stderr, flush=True)
    script = Path(__file__).with_name(args.driver + ".py")
    sys.argv = [str(script), *args.options]
    if args.driver in ("workload", "knowledge"):
        sys.argv.extend(["--external-limit-bytes", str(amount), "--limit-context", source])
    runpy.run_path(str(script), run_name="__main__")


if __name__ == "__main__":
    main()
