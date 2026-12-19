"""Only a fresh test subprocess may install a hard process limit."""
from pathlib import Path
import subprocess
import sys
import unittest


@unittest.skipUnless(sys.platform in ("linux", "win32") and sys.maxsize > 2**32,
                     "requires Windows or Linux x64")
class Limit(unittest.TestCase):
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
        import tempfile
        from unittest.mock import patch
        import workload_process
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
