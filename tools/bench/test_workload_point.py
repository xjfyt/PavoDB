"""Check that point writes are a distinct, verified, optional population."""
from copy import deepcopy
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench import Failure
import workload
from workload_report import empty_counts, signature, validate


def payload():
    fixture = signature("large", "long-tail")
    key = fixture["nodes"]
    base = 1_000_000 + key
    row = {"_id": key, "_label": "V", "id": key, "score": base}
    details = {
        "api": "PointWriter.set_i64", "durability": "immediate", "key": key,
        "initialScore": base, "finalScore": base + 6, "logicalBytes": 800,
        "recordBytes": len(json.dumps(row, separators=(",", ":"))),
        "pinnedCursorVerified": True, "indexesVerifiedAfterClose": True,
        "privateBytesBeforeWrites": 1000, "privateBytesWhilePinned": 1100,
        "privateBytesAfterClose": 1000, "writerOpenAndAuditMs": 42, "postIndexVerifyMs": 43,
    }
    times = {"raw": [3], "p50": 3, "p95": 3, "p99": 3, "max": 3}
    series = {"attempted": 1, "successful": 1, "failed": 0, "warmup": 5, "warmupFailed": 0,
              "failureExamples": [], "latencyNs": times, "firstRowNs": None}
    result = {
        "point": details, "failed": 0, "writerCopyBytes": 1000, "transactionWallMs": 50,
        "cleanReopenAndCheckMs": 2, "measurements": {
            "pinnedRead": dict(series, firstRowNs=times), "shortWrite": series},
    }
    return {"stage": "point", "input": fixture, "requestedSamples": 1, "result": result}


class Point(unittest.TestCase):
    def test_opt_in_only(self):
        for scale in ("small", "medium", "large"):
            self.assertNotIn("point", workload.plan("all", scale))
            self.assertEqual(workload.plan("point", scale), ["point"])
        self.assertEqual(empty_counts("point", 1000)["notSuccessful"], 2000)
        self.assertEqual(empty_counts("concurrent", 1000)["notSuccessful"], 2000)

    def test_recompute_counts_scores_and_postconditions(self):
        data = payload()
        report = validate("point", data, data["input"], 1, 1000)
        self.assertEqual(report["successful"], 2)
        for key, wrong in (("durability", "none"), ("pinnedCursorVerified", 1),
                           ("initialScore", 3), ("finalScore", 4), ("recordBytes", 1),
                           ("indexesVerifiedAfterClose", False), ("logicalBytes", 1001),
                           ("privateBytesWhilePinned", 0), ("writerOpenAndAuditMs", float("nan"))):
            invalid = deepcopy(data)
            invalid["result"]["point"][key] = wrong
            with self.subTest(key=key), self.assertRaises(Failure):
                validate("point", invalid, data["input"], 1, 1000)
        with self.assertRaises(Failure):
            validate("concurrent", data, data["input"], 1, 1000)

    def test_worker_crash_retains_entire_point_population(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "graph.pavo"
            source.write_bytes(b"fixture")
            state = workload.state(source, signature("large", "long-tail"))
            (root / "workload-rebuilt.json").write_text(json.dumps(state), encoding="utf-8")
            args = SimpleNamespace(worker=Path(sys.executable), scale="large",
                                   distribution="long-tail", stage="point", samples=1000,
                                   timeout=60, revision="test", limit_context="test",
                                   external_limit_bytes=1 << 29)
            with patch.object(workload, "execute", return_value=({"exit": -9}, b"", "")):
                report = workload.exercise(args, root, lambda r: None)
            self.assertEqual(report["status"], "failed")
            self.assertEqual(report["totals"]["unreported"], 2000)
            self.assertEqual(report["totals"]["successful"], 0)
            self.assertEqual(list(report["stages"]), ["point"])


if __name__ == "__main__":
    unittest.main()
