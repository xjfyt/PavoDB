"""Recovery checks must reject partial commits even if the guest booted."""
import json
import unittest

from guest_recovery import validate


def transcript(new=False, partial=False):
    nodes = [[0, 1], [2, 1]] if new else [[0, 0], [1, 0]]
    edges = [[0, 0, 0], [0, 2, 2], [0, 3, 2]] if new != partial else [[0, 0, 0], [0, 1, 1]]
    verify = {"ok": True, "operation": "verify"}
    rows = [{"columns": ["id", "rev"], "rows": nodes},
            {"columns": ["src", "mark", "dst"], "rows": edges},
            verify, {"columns": [], "rows": []},
            {"columns": ["ok"], "rows": [[9]]}, verify]
    return "\r\n".join(["{}", "PAVO_RECOVERY", *map(json.dumps, rows), "PAVO_CHECKED"])


class Recovery(unittest.TestCase):
    def test_durable_boundary(self):
        self.assertEqual(validate(transcript(), "before"), "old")
        self.assertEqual(validate(transcript(True), "ack"), "new")
        for new in [False, True]:
            self.assertEqual(validate(transcript(new), "pending"), "new" if new else "old")
            with self.assertRaises(ValueError):
                validate(transcript(new, True), "pending")
            with self.assertRaises(ValueError):
                validate(transcript(new), "before" if new else "ack")

    def test_out_of_space_requires_failed_write_and_preserved_graph(self):
        self.assertEqual(validate("PAVO_FULL\n" + transcript(), "space"), "old")
        for text in [transcript(), "PAVO_FULL\n" + transcript(True)]:
            with self.assertRaises(ValueError):
                validate(text, "space")

    def test_both_index_checks_and_followup_write_must_succeed(self):
        for text in [transcript().replace("true", "false", 1),
                     transcript().replace("[[9]]", "[[null]]"), transcript()[:-1],
                     "PAVO_FAIL missing\n" + transcript()]:
            with self.assertRaises(ValueError):
                validate(text, "before")
