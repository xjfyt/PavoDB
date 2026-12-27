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
DISK_EOF = """
import json, sys, time
assert json.loads(input())["op"] == "info"
if sys.argv[3] == "reject":
    print('{"type":"error","code":"budget","message":"audit failed"}')
else:
    print('{"type":"done","revision":0}')
for line in sys.stdin:
    op = json.loads(line)["op"]
    if op == "set":
        print('{"type":"done","revision":1,"changed":1,"encodedBytes":2}')
    elif op == "query":
        print('{"type":"batch","columns":["id"],"rows":[[1]]}')
    else:
        sys.exit(17)
time.sleep(float(sys.argv[1]))
sys.exit(int(sys.argv[2]))
"""


class WatchdogTests(unittest.TestCase):
    def assert_reaped(self, proc, worker):
        self.assertFalse(worker.is_alive())
        self.assertIsNotNone(proc.returncode)
        self.assertTrue(proc.stdin.closed)
        self.assertTrue(proc.stdout.closed)

    def disk_peer(self, delay=0, code=0, *, reject=False):
        spawn = subprocess.Popen

        def start(args, **kwargs):
            return spawn([sys.executable, "-I", "-S", "-u", "-c", DISK_EOF,
                          str(delay), str(code), "reject" if reject else "ok"], **kwargs)

        with patch("pavodb.subprocess.Popen", start):
            db = DiskSession(__file__, cli=sys.executable, write=True, timeout=8)
        self.addCleanup(db._dispose)
        return db

    def test_failed_open_preserves_info_error_despite_bad_exit(self):
        with self.assertRaises(PavoError) as failure:
            self.disk_peer(code=7, reject=True)
        self.assertEqual(failure.exception.stage, "budget")

    def test_idle_writer_can_finish_after_the_short_cleanup_deadline(self):
        # Simulate storage finishing its shutdown after acknowledging a write.
        db = self.disk_peer(delay=2.25)
        proc, worker = db._proc, db._watchdog
        with db:
            reply = db.set("V", "score", [{"key": 1, "value": 20}])
            self.assertEqual(reply["changed"], 1)
        self.assertEqual(proc.returncode, 0)
        self.assert_reaped(proc, worker)
        db.close()

    def test_disk_close_reports_timeout_or_bad_exit_without_reclassifying_a_receipt(self):
        for delay, code, stage in [(8, 0, "timeout"), (0, 7, "transport")]:
            with self.subTest(stage=stage):
                db = self.disk_peer(delay, code)
                proc, worker = db._proc, db._watchdog
                db.set("V", "score", [{"key": 1, "value": 20}])
                if delay:
                    db._timeout = 0.15
                with self.assertRaises(PavoError) as failure:
                    db.close()
                self.assertEqual(failure.exception.stage, stage)
                self.assertFalse(failure.exception.commit_unknown)
                self.assertNotEqual(proc.returncode, 0)
                self.assert_reaped(proc, worker)
                db.close()
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()

    def test_disk_exit_tries_clean_shutdown_and_preserves_body_error(self):
        for delay, code in [(2.25, 0), (0, 7)]:
            with self.subTest(code=code):
                db = self.disk_peer(delay, code)
                proc, worker = db._proc, db._watchdog
                body = LookupError("caller")
                with self.assertRaises(LookupError) as failure, db:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                    raise body
                self.assertIs(failure.exception, body)
                self.assertEqual(proc.returncode, code)
                self.assert_reaped(proc, worker)

    def test_disk_close_rejects_requests_before_waiting_for_exit(self):
        db = self.disk_peer()
        proc, worker = db._proc, db._watchdog
        wait = proc.wait

        def check_closed(*args, **kwargs):
            with self.assertRaisesRegex(RuntimeError, "closed"):
                db.info()
            db.close()
            return wait(*args, **kwargs)

        with patch.object(proc, "wait", side_effect=check_closed):
            db.close()
        self.assertEqual(proc.returncode, 0)
        self.assert_reaped(proc, worker)

    def test_closing_during_a_pending_batch_uses_best_effort_cleanup(self):
        with self.disk_peer(code=7) as db:
            proc, worker = db._proc, db._watchdog
            with db.pages("q") as pages:
                self.assertEqual(next(pages).rows, [[1]])
                db.close()
        self.assertEqual(proc.returncode, 7)
        self.assert_reaped(proc, worker)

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
