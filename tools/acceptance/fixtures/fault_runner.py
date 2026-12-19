"""Create an isolated test runner for Python or MCP lifecycle checks."""

import os
from pathlib import Path
import subprocess
import tempfile
import time


SOURCE = Path(__file__).resolve().with_suffix(".rs")


def cleanup(directory):
    # Windows may retain an image mapping briefly after wait() returned.
    # Retry only that platform's access, sharing and pending-delete errors.
    deadline = time.monotonic() + 3
    while True:
        try:
            directory.cleanup()
            return
        except OSError as exc:
            if getattr(exc, "winerror", None) not in (5, 32, 33, 145) or time.monotonic() >= deadline:
                raise
            time.sleep(0.05)


def fault_runner(test, mode):
    directory = tempfile.TemporaryDirectory(prefix="pavo-test-peer-")
    test.addCleanup(cleanup, directory)
    runner = Path(directory.name) / (mode + (".exe" if os.name == "nt" else ""))
    subprocess.run(["rustc", "--edition=2024", SOURCE, "-o", runner],
                   cwd=SOURCE.parents[3], check=True, timeout=60)
    return runner


def locked(runner):
    probe = subprocess.run([runner, "--probe"], timeout=3)
    if probe.returncode != 42:
        probe.check_returncode()
    return probe.returncode == 42
