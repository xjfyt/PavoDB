"""Exercise ordinary commit errors and disk write errors over real pipes."""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

from pavodb import DiskSession, PavoError, Session


PEER = """
import json, sys
for line in sys.stdin:
    op = json.loads(line)["op"]
    if op == "info":
        print('{"type":"done","revision":0}')
    elif op == "set":
        if sys.argv[1] == "null":
            break
        print(sys.argv[1])
    else:
        sys.exit(1)
"""
STORAGE = {"type": "error", "code": "storage", "message": "write failed"}
RUNNER = os.environ.get("PAVO_RUNNER", Path(__file__).resolve().parents[2] / "target/debug" /
                        ("pavo-runner.exe" if os.name == "nt" else "pavo-runner"))
COMMIT_PEER = """
import json, sys, time
for op in ("open", "begin", "commit"):
    request = json.loads(input())
    if request["op"] != op or (op == "begin" and request["readOnly"] is not json.loads(sys.argv[1])):
        sys.exit(1)
    if op == "commit":
        print("commit", file=sys.stderr, flush=True)
        if sys.argv[2] == "timeout":
            time.sleep(8)
        break
    print(json.dumps(dict(id=request["id"], ok=True, columns=[], rows=[], more=False,
                          inTransaction=op == "begin")))
"""


class RunnerCommitErrors(unittest.TestCase):
    def test_lost_commit_reply_is_uncertain_only_for_a_writer(self):
        spawn = subprocess.Popen
        for read_only in (True, False):
            for stage in ("transport", "timeout"):
                def start(args, **kwargs):
                    kwargs["stderr"] = subprocess.PIPE
                    proc = spawn([sys.executable, "-I", "-S", "-u", "-c", COMMIT_PEER,
                                  json.dumps(read_only), stage], **kwargs)
                    self.addCleanup(proc.stderr.close)
                    return proc

                with self.subTest(read_only=read_only, stage=stage), patch("pavodb.subprocess.Popen", start):
                    with Session(runner=sys.executable, timeout=5) as db:
                        proc = db._proc
                        with self.assertRaises(PavoError) as failure:
                            with db.transaction(read_only=read_only):
                                if stage == "timeout":
                                    db._timeout = 0.15
                        self.assertEqual(failure.exception.stage, stage)
                        self.assertIs(failure.exception.commit_unknown, not read_only)
                        self.assertIs("Reopen" in str(failure.exception), not read_only)
                        self.assertIsNotNone(proc.returncode)
                        self.assertEqual(proc.stderr.read().strip(), b"commit")
                        with self.assertRaisesRegex(RuntimeError, "closed"):
                            db.query("RETURN 1")

    def test_import_receipt_is_rejected_before_storage_commit(self):
        with Session(runner=RUNNER) as db:
            completed = False
            with self.assertRaises(PavoError) as failure:
                with db.transaction(read_only=False):
                    db.query("CREATE NODE TABLE PavoImportV1(ticket STRING PRIMARY KEY,digest STRING)")
                    db.query("CREATE (:PavoImportV1 {ticket:'format',digest:'pavodb/import/v1'})")
                    completed = True
            self.assertTrue(completed)
            self.assertEqual(failure.exception.stage, "import")
            self.assertFalse(failure.exception.commit_unknown)
            with self.assertRaisesRegex(RuntimeError, "closed"):
                db.query("RETURN 1")

    def test_storage_failure_at_write_commit_is_conservatively_unknown(self):
        for read_only, stage, unknown in [(False, "storage", True), (True, "storage", False),
                                          (False, "constraint", False)]:
            with self.subTest(read_only=read_only, stage=stage):
                with Session(runner=RUNNER) as db:
                    rpc = db._rpc

                    def lose_ack(op, **fields):
                        reply = rpc(op, **fields)
                        if op == "commit":
                            raise PavoError(stage, "simulated failure")
                        return reply

                    with patch.object(db, "_rpc", lose_ack), self.assertRaises(PavoError) as failure:
                        with db.transaction(read_only=read_only):
                            if not read_only:
                                db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY)")
                    self.assertEqual(failure.exception.stage, stage)
                    self.assertIs(failure.exception.commit_unknown, unknown)
                    with self.assertRaisesRegex(RuntimeError, "closed"):
                        db.query("RETURN 1")


class DiskWriteErrors(unittest.TestCase):
    def peer(self, reply):
        spawn = subprocess.Popen

        def start(args, **kwargs):
            self.assertEqual(args[1], "--disk-session")
            return spawn([sys.executable, "-u", "-c", PEER, json.dumps(reply)], **kwargs)

        # Only the SDK's ordinary file preflight touches this local test file.
        with patch("pavodb.subprocess.Popen", start):
            db = DiskSession(__file__, cli=sys.executable, write=True, timeout=5)
        self.addCleanup(db.close)
        return db

    def test_unknown_or_legacy_storage_error_closes_cleanly(self):
        for reply in (dict(STORAGE, commitUnknown=True), STORAGE):
            with self.subTest(reply=reply), self.peer(reply) as db:
                proc = db._proc
                with self.assertRaises(PavoError) as failure:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                self.assertEqual(failure.exception.stage, "storage")
                self.assertTrue(failure.exception.commit_unknown)
                self.assertIn("Reopen", str(failure.exception))
                self.assertEqual(proc.returncode, 0)
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()

    def test_precommit_rejection_keeps_session_usable(self):
        for reply in (dict(STORAGE, commitUnknown=False), dict(STORAGE, code="transaction")):
            with self.subTest(reply=reply), self.peer(reply) as db:
                with self.assertRaises(PavoError) as failure:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                self.assertEqual(failure.exception.stage, reply["code"])
                self.assertFalse(failure.exception.commit_unknown)
                self.assertEqual(db.info()["revision"], 0)

    def test_missing_or_invalid_receipt_is_uncertain(self):
        for reply in (None, dict(STORAGE, commitUnknown=0), dict(STORAGE, commitUnknown="false"),
                      {"type": "done", "revision": 1},
                      {"type": "done", "revision": 1, "changed": True, "encodedBytes": 32},
                      {"type": "done", "revision": 1, "changed": 1, "encodedBytes": 0},
                      {"type": "batch", "columns": [], "rows": []}):
            with self.subTest(reply=reply), self.peer(reply) as db:
                with self.assertRaises(PavoError) as failure:
                    db.set("V", "score", [{"key": 1, "value": 20}])
                self.assertEqual(failure.exception.stage, "transport")
                self.assertTrue(failure.exception.commit_unknown)
                with self.assertRaisesRegex(RuntimeError, "closed"):
                    db.info()
