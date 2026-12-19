"""Harness-only tests. No database or pre-existing fixtures required."""

from contextlib import contextmanager, redirect_stderr
from io import StringIO
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest import mock

import bench


class WorkloadTests(unittest.TestCase):
    def test_graph_invariants(self):
        graph, digest = bench.generate(20, 200, 42, "uniform")
        self.assertEqual((graph, digest), bench.generate(20, 200, 42, "uniform"))
        self.assertNotEqual(digest, bench.generate(20, 200, 43, "uniform")[1])
        self.assertEqual(sum(map(len, graph)), 200)
        self.assertEqual(graph[-1], [])
        self.assertTrue(all(19 not in out for out in graph))
        self.assertEqual(graph[0][:3], [0, 1, 1])
        skew, other_digest = bench.generate(20, 200, 42, "skew")
        self.assertNotEqual(digest, other_digest)
        self.assertGreater(len(skew[0]), len(graph[0]))

    def test_oracle_preserves_repeated_walks(self):
        graph = [[0, 1, 1], [2], []]
        expected = bench.answers(graph, "twoHop", 0)
        self.assertEqual(expected, [0, 1, 1, 2, 2])
        bench.verify([[1], [2], [1], [0], [2]], expected)
        with self.assertRaisesRegex(bench.Failure, "multiplicity"):
            bench.verify([[1], [2], [0], [2]], expected)

    def test_no_boolean_integer_coercion(self):
        for item in (True, 1.0, "1", None):
            with self.assertRaises(bench.Failure):
                bench.verify([[item]], [1])

    def test_percentile_nearest_rank(self):
        self.assertEqual(bench.summary(list(range(100, 0, -1))),
                         dict(count=100, max=100, p50=50, p95=95, p99=99))

    def test_invalid_limits(self):
        for option in ("--timeout", "--samples", "--nodes", "--edges", "--batch"):
            with redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                bench.parse_args(["--runner", sys.executable, option, "0"])


class ProtocolTests(unittest.TestCase):
    def probe(self, code, timeout=5):
        child = bench.Runner([sys.executable, "-c", code], None, time.monotonic() + 10,
                             timeout)
        try:
            child.call("open", path=":memory:")
        finally:
            child.cleanup()
            self.assertIsNotNone(child.child.poll())

    def test_response_id_mismatch(self):
        with self.assertRaisesRegex(bench.Failure, "id mismatch"):
            self.probe("input(); print('{\"id\":42}')")

    def test_overlong(self):
        with self.assertRaisesRegex(bench.Failure, "frame size"):
            self.probe(f"input(); print('x' * {bench.MAX_LINE})")

    def test_exit_during_request(self):
        with self.assertRaises(bench.Failure) as failure:
            self.probe("input()")
        self.assertEqual(failure.exception.status, "crash")

    def test_timeout_and_reap(self):
        with self.assertRaises(bench.Failure) as failure:
            self.probe("import time; time.sleep(60)", 0.2)
        self.assertEqual(failure.exception.status, "timeout")

    def test_unknown_cannot_mutate_input(self):
        @contextmanager
        def corrupt(args, path):
            path.write_bytes(b"replaced")
            raise bench.Rejected("storage", "open", "unknown version")
            yield

        with tempfile.TemporaryDirectory() as work, mock.patch.object(bench, "connect", corrupt):
            with self.assertRaisesRegex(bench.Failure, "file changed"):
                bench.unknown_file(None, Path(work) / "unknown")


if __name__ == "__main__":
    unittest.main()
