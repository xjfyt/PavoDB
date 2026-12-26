"""Exercise disk write errors over real pipes with a scripted local peer."""
import json
import subprocess
import sys
import unittest
from unittest.mock import patch

from pavodb import DiskSession, PavoError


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
