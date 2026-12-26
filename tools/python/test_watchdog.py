"""Per-session timeout, cancellation and cleanup on local synthetic peers."""
import gc
import os
from pathlib import Path
import subprocess
import sys
import threading
import unittest
from unittest.mock import Mock, patch

from pavodb import DiskSession, PavoError, Session, _Watchdog


ROOT = Path(__file__).resolve().parents[2]
RUNNER = os.environ.get("PAVO_RUNNER", ROOT / "target/debug" /
                        ("pavo-runner.exe" if os.name == "nt" else "pavo-runner"))
STALL = """
import json, sys, time
assert json.loads(input())["op"] == "info"
print('{"type":"done","revision":0}')
if sys.argv[1] == "read":
    assert json.loads(input())["op"] == "set"
time.sleep(8)
"""


class WatchdogTests(unittest.TestCase):
    def assert_reaped(self, proc, worker):
        self.assertFalse(worker.is_alive())
        self.assertIsNotNone(proc.returncode)
        self.assertTrue(proc.stdin.closed)
        self.assertTrue(proc.stdout.closed)

    def test_paging_reuses_one_worker_and_joins_on_close(self):
        with Session(runner=RUNNER) as db:
            proc, worker = db._proc, db._watchdog
            ids = list(range(512))
            with patch.object(threading.Thread, "start", side_effect=AssertionError("extra thread")):
                result = db.query("UNWIND $ids AS x RETURN x", {"ids": ids}, page_size=1)
            self.assertEqual(result.rows, [[i] for i in ids])
            self.assertTrue(worker.is_alive())
        db.close()
        self.assert_reaped(proc, worker)

    def test_rearm_ignores_old_deadline_and_timeout_claim_wins_disarm(self):
        worker = _Watchdog()
        checked, claimed, release = threading.Event(), threading.Event(), threading.Event()
        now = 0

        def clock():
            if threading.current_thread() is worker:
                checked.set()
            return now

        def kill():
            claimed.set()
            release.wait(5)

        proc = Mock(kill=Mock(side_effect=kill))
        worker.start()
        self.addCleanup(worker.close)
        self.addCleanup(release.set)
        with patch("pavodb.monotonic", clock):
            worker.arm(proc, 30)
            self.assertTrue(checked.wait(5))
            with worker._condition:
                now = 29
                self.assertFalse(worker.disarm())
                checked.clear()
                worker.arm(proc, 30)
                now = 31  # The previous deadline passed while a new request was active.
            self.assertTrue(checked.wait(5))
            with worker._condition:
                proc.kill.assert_not_called()
                now = 60
                worker._condition.notify()
            self.assertTrue(claimed.wait(5))
            self.assertTrue(worker.disarm())
            release.set()
            worker.close()
            proc.kill.assert_called_once_with()

    def test_timeout_interrupts_both_blocked_write_and_blocked_read(self):
        spawn = subprocess.Popen
        for mode in ("write", "read"):
            def start(args, **kwargs):
                return spawn([sys.executable, "-u", "-c", STALL, mode], **kwargs)

            with self.subTest(mode=mode), patch("pavodb.subprocess.Popen", start):
                with DiskSession(__file__, cli=sys.executable, write=True, timeout=5) as db:
                    proc, worker = db._proc, db._watchdog
                    db._timeout = 0.15  # Start with a generous allowance for interpreter startup.
                    label = "V" * (960 * 1024) if mode == "write" else "V"
                    with self.assertRaises(PavoError) as failure:
                        db.set(label, "score", [{"key": 1, "value": 20}])
                    self.assertEqual(failure.exception.stage, "timeout")
                    self.assertTrue(failure.exception.commit_unknown)
                    self.assert_reaped(proc, worker)
                    with self.assertRaisesRegex(RuntimeError, "closed"):
                        db.info()

    def test_interrupt_reaps_worker_and_runner(self):
        with Session(runner=RUNNER) as db:
            proc, worker = db._proc, db._watchdog
            with patch.object(proc.stdout, "readline", side_effect=KeyboardInterrupt):
                with self.assertRaises(KeyboardInterrupt):
                    db.query("RETURN 1")
            self.assert_reaped(proc, worker)

    def test_worker_start_failure_closes_pipes_and_runner(self):
        spawn = subprocess.Popen
        children = []

        def start(*args, **kwargs):
            children.append(spawn(*args, **kwargs))
            return children[-1]

        with patch("pavodb.subprocess.Popen", start), \
                patch.object(_Watchdog, "start", side_effect=RuntimeError("no threads")):
            with self.assertRaisesRegex(RuntimeError, "no threads"):
                Session(runner=RUNNER)
        self.assertEqual(len(children), 1)
        self.assertIsNotNone(children[0].returncode)
        self.assertTrue(children[0].stdin.closed)
        self.assertTrue(children[0].stdout.closed)

    def test_abandoned_session_is_not_retained_by_worker(self):
        db = Session(runner=RUNNER)
        proc, worker = db._proc, db._watchdog
        del db
        gc.collect()
        self.assert_reaped(proc, worker)
