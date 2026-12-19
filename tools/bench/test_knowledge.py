"""Pin the denominators and version guarantees of the local retrieval profile."""
from copy import deepcopy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from knowledge import measure_writes, validate


class KnowledgeReport(unittest.TestCase):
    def fixture(self):
        sample = {"raw": [3, 1, 2], "p50": 2, "p95": 3, "p99": 3, "max": 3}
        def coverage(version):
            return dict(checkpoint={"seq": version}, dimension=16, documents=30-2*version,
                        lexical=version, vector=version, reasoning=version, communities=version)
        return dict(version=1, seed=42, warmup=5, sourceDocuments=32, queries=3, dimension=16,
                    distance="cosine", ef=64, k=10, failures=0, denominator=30, scoreMismatches=0,
                    perQueryOverlap=[10, 9, 8], matches=27, recall=.9, exactNs=sample,
                    indexedNs=deepcopy(sample), initial=coverage(1), final=coverage(2),
                    cacheBytes=20, observedStaleWindowNs=20, refreshNs=15)

    def test_denominators_and_coverage(self):
        m = self.fixture()
        validate(m, 32, 3)
        for k, v in (("failures", 1), ("recall", 1), ("denominator", 27),
                     ("scoreMismatches", 1), ("observedStaleWindowNs", 1),
                     ("perQueryOverlap", [9, 11, 7]), ("perQueryOverlap", [10, 9, 8.0]),
                     ("matches", 28), ("seed", 1), ("queries", 2), ("distance", "euclidean")):
            with self.subTest(key=k), self.assertRaises(ValueError):
                validate(dict(m, **{k: v}), 32, 3)
        for stage, field, value in (("final", "reasoning", 1), ("initial", "vector", 2),
                                    ("initial", "documents", 32), ("final", "communities", 1),
                                    ("exactNs", "raw", [2, 3]), ("indexedNs", "p95", 2)):
            bad = deepcopy(m)
            bad[stage][field] = value
            with self.subTest(key=field), self.assertRaises(ValueError):
                validate(bad, 32, 3)

    def test_control_order_and_delta(self):
        def sample(command, root, **kwargs):
            _, path, size, mode = command
            self.assertEqual(path.read_bytes(), b"before")
            self.assertEqual(size, 32)
            if mode == "append":
                path.write_bytes(b"after123")
            return dict(exit=0, writeBytes=112 if mode == "append" else 12, ioSource="IO"), b"", ""
        with tempfile.TemporaryDirectory() as directory, patch("knowledge.execute", sample):
            root = Path(directory)
            (root / "before.pavo").write_bytes(b"before")
            controls = []
            delta = measure_writes("example", root, 32, 4, controls)
            self.assertEqual([x["operation"] for x in controls], ["open", "append", "append", "open"])
            self.assertEqual(delta["writeToPayloadRatio"], 25)
            self.assertEqual(delta["extraFileBytes"], 2)

    def test_partial_control_cannot_pass(self):
        with tempfile.TemporaryDirectory() as directory, patch("knowledge.execute") as run:
            root = Path(directory)
            (root / "before.pavo").write_bytes(b"before")
            run.return_value = ({"exit": -6}, b"", "aborted")
            controls = []
            with self.assertRaisesRegex(ValueError, "aborted"):
                measure_writes("example", root, 32, 4, controls)
            self.assertEqual(controls[0]["exit"], -6)
