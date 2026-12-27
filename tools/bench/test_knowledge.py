"""Pin the denominators and version guarantees of the local retrieval profile."""
from contextlib import redirect_stdout
from copy import deepcopy
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from knowledge import main, measure_writes, validate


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

    def test_numeric_aliases_are_not_v1_counters(self):
        m = self.fixture()
        for k, value in (("version", True), ("seed", 42.0), ("queries", 3.0),
                         ("failures", False), ("scoreMismatches", False), ("cacheBytes", True),
                         ("matches", 27.0), ("refreshNs", -1), ("observedStaleWindowNs", 20.0)):
            with self.subTest(key=k), self.assertRaises(ValueError):
                validate(dict(m, **{k: value}), 32, 3)
        for stage, field, value in (("initial", "checkpoint", {"seq": True}),
                                    ("initial", "lexical", True), ("final", "documents", 26.0),
                                    ("exactNs", "max", 3.0), ("indexedNs", "p99", 3.0)):
            bad = deepcopy(m)
            bad[stage][field] = value
            with self.subTest(key=field), self.assertRaises(ValueError):
                validate(bad, 32, 3)
        full = dict(m, matches=30, perQueryOverlap=[10] * 3, recall=1.0)
        validate(full, 32, 3)
        with self.assertRaises(ValueError):
            validate(dict(full, recall=True), 32, 3)
        with tempfile.TemporaryDirectory() as tmp, self.assertRaisesRegex(ValueError, "payload"):
            measure_writes("example", Path(tmp), 32, True, [])

    def test_invalid_worker_json_preserves_the_failure_report(self):
        valid = json.dumps(dict(self.fixture(), updatePayloadBytes=4)).encode()
        metrics = {"exit": 0, "writeBytes": 123}
        for field in (rb'"\u0073eed":99', b'"extra":1e999', rb'"extra":"\ud800"'):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as tmp:
                raw = b"{" + field + b"," + valid[1:]
                path = Path(tmp) / "result.json"
                args = ["knowledge.py", "--worker", __file__, "--documents", "32",
                        "--queries", "3", "--report", str(path)]
                with patch("sys.argv", args), patch("knowledge.measure_writes") as control, \
                        patch("knowledge.platform.platform", return_value="test-host"), \
                        patch("knowledge.subprocess.check_output", return_value="a" * 40), \
                        patch("knowledge.execute", return_value=(metrics, raw, "")), \
                        redirect_stdout(io.StringIO()):
                    self.assertEqual(main(), 1)
                control.assert_not_called()
                report = json.loads(path.read_bytes())
                json.dumps(report, ensure_ascii=False, allow_nan=False).encode("utf-8")
                self.assertEqual((report["status"], report["process"]), ("failed", metrics))
                self.assertTrue(report["error"])
                self.assertNotIn("measurement", report)
                self.assertNotIn("writes", report)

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
