"""Only a fresh test subprocess may install a hard process limit."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import workload_process


class StreamFiles(unittest.TestCase):
    def test_utf8_input_and_output(self):
        script = "图🦚\n"
        echo = "import sys; sys.stdout.buffer.write(sys.stdin.buffer.read())"
        # Only the fixture may write to the measured streams. Even a verbose
        # parent and a site directory with startup hooks must not add bytes.
        with tempfile.TemporaryDirectory() as root, patch.dict("os.environ", PYTHONVERBOSE="1"):
            metrics, data, error = workload_process.execute(
                [sys.executable, "-I", "-S", "-c", echo], root, script=script, timeout=10)
        self.assertEqual((metrics["exit"], data, error), (0, script.encode(), ""))
        count = len(script.encode())
        self.assertEqual(metrics["streamFileBytes"],
                         dict(stdin=count, stdout=count, stderr=0, total=2 * count))

    def test_failed_worker_counts_full_diagnostic(self):
        fail = ("import sys; sys.stdout.buffer.write(b'out'); "
                "sys.stderr.buffer.write(b'x' * 5000); sys.exit(7)")
        with tempfile.TemporaryDirectory() as root:
            metrics, data, error = workload_process.execute(
                [sys.executable, "-I", "-S", "-c", fail], root, timeout=10)
        self.assertEqual((metrics["exit"], data, error), (7, b"out", "x" * 4096))
        self.assertEqual(metrics["streamFileBytes"],
                         dict(stdin=0, stdout=3, stderr=5000, total=5003))


@unittest.skipUnless(sys.platform in ("linux", "win32") and sys.maxsize > 2**32,
                     "requires Windows or Linux x64")
class Limit(unittest.TestCase):
    def test_cpu_time_is_measured_in_the_worker(self):
        # Spin on process time so wall-clock contention cannot satisfy the test.
        worker = """import time
start = time.process_time()
while time.process_time() - start < 0.08:
    sum(range(500))
"""
        # A Windows venv launcher spawns another process. The worker handle
        # must refer to the interpreter that actually runs this busy loop.
        exe = sys.executable
        if sys.platform == "win32":
            exe = getattr(sys, "_base_executable", None) or exe
        with tempfile.TemporaryDirectory() as root:
            metrics, _, error = workload_process.execute(
                [exe, "-I", "-S", "-c", worker], root, timeout=30)
        self.assertEqual((metrics["exit"], error), (0, ""))
        self.assertEqual(metrics["cpuSource"], "wait4" if sys.platform == "linux" else "GetProcessTimes")
        self.assertGreaterEqual(metrics["userCpuSeconds"], 0)
        self.assertGreaterEqual(metrics["systemCpuSeconds"], 0)
        self.assertGreaterEqual(metrics["userCpuSeconds"] + metrics["systemCpuSeconds"], 0.075)

    def test_child_inherits_and_cannot_allocate_more(self):
        script = """
import subprocess, sys
import limit_worker
print(limit_worker.install(128*2**20))
result = subprocess.run([sys.executable, "-c", '''
try:
    x = bytearray(160*2**20)
except MemoryError:
    print("bounded")
    raise SystemExit(0)
raise SystemExit(1)
'''],timeout=10)
raise SystemExit(result.returncode)
"""
        run = subprocess.run([sys.executable, "-c", script], cwd=Path(__file__).parent,
                             capture_output=True, timeout=20)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b"bounded", run.stdout)

    @unittest.skipUnless(sys.platform == "linux", "Linux accounting")
    def test_reaped_child_io(self):
        original = workload_process.io_sample

        def zombie_denied(path):
            if path != "/proc/self/io":
                raise PermissionError
            return original(path)

        with patch.object(workload_process, "io_sample", side_effect=zombie_denied), \
                tempfile.TemporaryDirectory() as root:
            metrics, data, _ = workload_process.execute(
                [sys.executable, "-c", "import sys;sys.stdout.buffer.write(b'x'*5000)"], root)
        self.assertEqual(len(data), 5000)
        self.assertEqual(metrics["exit"], 0)
        self.assertGreaterEqual(metrics["writeBytes"], len(data))
        self.assertIn("wait4 delta", metrics["ioSource"])
