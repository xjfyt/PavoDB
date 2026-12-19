"""Oracle, response classification and deadline tests. No database required."""

from contextlib import redirect_stderr
from io import StringIO
import json
import sys
import time
import unittest
from unittest.mock import Mock

from bench import Failure, Runner
import commit_crash as crash


def graph(state, appended=False):
    nodes, edges = crash.model(16, state, appended)
    rows = [[list(row) for row in bag.elements()] for bag in (nodes, nodes, edges, edges)]
    rows[1] = [[key, key, rev] for key, rev in nodes.elements()]
    return rows


def check(rows, expected=None, appended=False):
    db = Mock()
    db.query.side_effect = rows
    return crash.verify(db, 16, expected, appended)


class RecoveryOracleTests(unittest.TestCase):
    def test_complete_snapshots(self):
        for state in ("old", "new"):
            for append in (False, True):
                rows = graph(state, append)
                rows[3].reverse()
                self.assertEqual(check(rows, appended=append), state)

    def test_ack_visibility(self):
        with self.assertRaisesRegex(Failure, "expected new"):
            check(graph("old"), "new")
        with self.assertRaisesRegex(Failure, "expected old"):
            check(graph("new"), "old")

    def test_mixed_snapshot_and_index_corruption(self):
        swapped = graph("old")
        swapped[1][0][0], swapped[1][1][0] = swapped[1][1][0], swapped[1][0][0]
        with self.assertRaisesRegex(Failure, "key lookup"):
            check(swapped)
        for i in range(4):
            rows = graph("new")
            rows[i] = graph("old")[i]
            with self.assertRaises(Failure):
                check(rows)
            rows = graph("new")
            rows[i].append(rows[i][0])
            with self.assertRaises(Failure):
                check(rows)

    def test_missing_probe_and_bad_attributes(self):
        with self.assertRaises(Failure):
            check(graph("old"), appended=True)
        for value in (True, 1.0, 7, None):
            rows = graph("new")
            rows[0][0][1] = value
            with self.assertRaises(Failure):
                check(rows)

    def test_coverage_requires_unacknowledged_sample(self):
        cases = [dict(status="pass", reply="ack", recovered="new"),
                 dict(status="pass", reply="notSent", recovered="old")]
        self.assertEqual(crash.summarize(cases)["status"], "inconclusive")
        cases.append(dict(status="pass", reply="missing", recovered="old"))
        cases.append(dict(status="pass", reply="partial", recovered="new"))
        self.assertEqual(crash.summarize(cases),
                         dict(status="pass", failed=0, unconfirmed={"old": 1, "new": 1}))
        cases.append(dict(status="error"))
        self.assertEqual(crash.summarize(cases)["status"], "fail")


class KillTests(unittest.TestCase):
    def test_buffered_frames(self):
        db = Runner.__new__(Runner)
        db.seq = 7
        ack = dict(id=7, ok=True, inTransaction=False, rows=[], columns=[], more=False)
        frame = json.dumps(ack).encode()
        self.assertEqual(crash.reply_status(db, b""), "missing")
        self.assertEqual(crash.reply_status(db, frame[:-3]), "partial")
        self.assertEqual(crash.reply_status(db, frame + b"\n"), "ack")
        for bad in (dict(id=6), dict(inTransaction=True), dict(more=True),
                    dict(ok=False, stage="storage", error="commit failure")):
            with self.assertRaises(Failure):
                crash.reply_status(db, json.dumps({**ack, **bad}).encode() + b"\n")

    def test_forced_stop_before_reply(self):
        db = Runner([sys.executable, "-c", "import time; input(); time.sleep(30)"],
                    None, time.monotonic() + 10, 5)
        try:
            info = {}
            self.assertEqual(crash.interrupt(db, 1, info), "missing")
            self.assertGreaterEqual(info["flushToKillRequestMs"], 1)
        finally:
            db.cleanup()
            self.assertIsNotNone(db.child.poll())
            self.assertFalse(db.worker.is_alive())

    def test_limits(self):
        for option in (["--nodes", "4097"], ["--rounds", "0"], ["--budget", "0"],
                       ["--delays-ms", "-1"], ["--delays-ms", "1001"],
                       ["--delays-ms"] + ["0"] * 17, ["--database", "example"]):
            with redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                crash.parse_args(["--runner", sys.executable, *option])


if __name__ == "__main__":
    unittest.main()
