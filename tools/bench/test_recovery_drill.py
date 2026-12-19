"""Independent checks for the local recovery drill. No external service needed."""

import contextlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock

from bench import Failure
import recovery_drill as drill


class RecoveryTest(unittest.TestCase):
    def test_missing_increment_and_duplicate_effect_rejected(self):
        for pair in ((False,), (True, True), (1,), (True, 0)):
            with self.subTest(pair=pair), self.assertRaises(Failure):
                target = Mock()
                target.call.side_effect = [{"written": value} for value in pair]
                drill.catch_up(target, [{"id": "A"}], {"seq": 3})

    def test_same_sequence_different_digest_rejected(self):
        target = Mock()
        target.call.side_effect = [{"written": True}, {"written": False},
                                   {"head": {"seq": 3, "digest": "old"}}]
        with self.assertRaisesRegex(Failure, "divergent"):
            drill.catch_up(target, [{"id": "A"}], {"seq": 3, "digest": "new"})

    def test_observed_target_is_separate_from_lost_writes(self):
        def sample(ns, replayed=1):
            return dict(elapsedNs=ns, acknowledged=1, replayed=replayed)

        probe = Mock(side_effect=[sample(10**9), sample(10**9 + 1)])
        results = drill.run([("fake", probe, None)], 2, 1)
        self.assertEqual(results["status"], "late")
        self.assertEqual(results["failed"], 0)
        self.assertEqual(results["overTarget"], 1)
        probe = Mock(side_effect=[sample(1, 0), OSError("bad"), sample(10)])
        results = drill.run([("fake", probe, None)], 3, 1)
        self.assertEqual(results["status"], "fail")
        self.assertEqual(results["failed"], 2)
        self.assertEqual(results["samples"][2]["status"], "pass")
        for call in probe.call_args_list:
            self.assertFalse(call.args[1].exists())

    def test_refuse_to_overwrite_existing_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "report.json"
            path.write_bytes(b"previous")
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                drill.main(["--report", str(path), "--bin-dir", tmp])
            self.assertEqual(path.read_bytes(), b"previous")


if __name__ == "__main__":
    unittest.main()
