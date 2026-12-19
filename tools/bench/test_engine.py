"""Deterministic harness checks, independent of any installed PavoDB binary."""

from contextlib import redirect_stderr
import io
import sys
import unittest
from unittest.mock import patch

import engine


class EngineTest(unittest.TestCase):
    def options(self, *extra):
        return engine.parse_args(["--runner", sys.executable, *extra])

    def test_fixture_and_order(self):
        args = self.options("--nodes", "128", "--edges", "512")
        data = engine.fixture(args)
        self.assertEqual(data, engine.fixture(args))
        self.assertEqual(data.graph[0][:3], [0, 1, 1])
        self.assertEqual(data.graph[-1], [])
        self.assertEqual(len(data.edges), 512)
        self.assertEqual(len(data.top), 20)
        rows = [list(r) for r in data.top]
        engine.pairs(rows, data.top, ordered=True)
        with self.assertRaises(engine.Failure):
            engine.pairs(rows[::-1], data.top, ordered=True)

    def test_multiset_and_integer_checks(self):
        expected = [(1, 2), (1, 2), (2, 3)]
        engine.pairs([[2, 3], [1, 2], [1, 2]], expected)
        with self.assertRaises(engine.Failure):
            engine.pairs([[2, 3], [2, 3], [1, 2]], expected)
        with self.assertRaises(engine.Failure):
            engine.pairs([[True, 2]], [(1, 2)])

    def test_bounds_and_existing_report(self):
        for options in (["--nodes", "127"], ["--edges", "16001"],
                        ["--nodes", "128", "--edges", "1537"],
                        ["--report", __file__], ["--rounds", "0"]):
            with self.subTest(options=options), redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    self.options(*options)

    def test_alternation_and_medians(self):
        paths = []

        def synthetic(args, path, data, row, times):
            paths.append(path)
            times["point"] = [2.0 if row["role"] == "baseline" else 1.0]
            row["status"] = "pass"

        args = self.options("--rounds", "2", "--baseline", sys.executable)
        with patch.object(engine, "exercise", synthetic):
            report = engine.compare(args)
        self.assertEqual([r["role"] for r in report["runs"]],
                         ["baseline", "candidate", "candidate", "baseline"])
        self.assertEqual(len(set(paths)), 4)
        self.assertFalse(any(p.parent.exists() for p in paths))
        self.assertEqual(report["ms"]["candidate"]["point"]["count"], 2)
        self.assertEqual(report["baselineOverCandidateP50"]["point"], 2)

    def test_failure_suppresses_comparison(self):
        args = self.options("--baseline", sys.executable)
        with patch.object(engine, "exercise", side_effect=engine.Failure("timeout", "late")):
            report = engine.compare(args)
        self.assertEqual(report["status"], "fail")
        self.assertEqual(report["runs"][0]["status"], "timeout")
        self.assertNotIn("ms", report)
        self.assertNotIn("baselineOverCandidateP50", report)


if __name__ == "__main__":
    unittest.main()
