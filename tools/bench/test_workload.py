"""Guard workload parameters, timing recomputation and process failure accounting."""
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench import Failure
import workload
from workload_report import check_counts, distribution_ns, signature
from workload_writes import compare


class Reports(unittest.TestCase):
    def test_fixture_and_schedule(self):
        spec = signature("small", "uniform")
        self.assertEqual(spec["firstRandomEdge"], [1, 1459])
        self.assertEqual(spec["lastEdge"], [846, 8099])
        self.assertNotEqual(spec["lastEdge"], signature("small", "long-tail")["lastEdge"])
        self.assertEqual(workload.plan("all", "small"),
                         ["prepare", "verify", "read", "reopen", "concurrent"])
        self.assertEqual(workload.plan("all", "large"),
                         ["seed", "rebuild", "verify", "read", "reopen"])
        self.assertEqual(workload.plan("concurrent", "large"), ["concurrent"])

    def test_check_denominator_even_when_a_request_fails(self):
        timing = {"raw": [2, 1, 3], "p50": 2, "p95": 3, "p99": 3, "max": 3}
        series = {"attempted": 4, "successful": 3, "failed": 1, "warmup": 5,
                  "warmupFailed": 0, "failureExamples": [{"stage": "budget"}],
                  "latencyNs": timing, "firstRowNs": None}
        row = {"measurements": {"reopen": series}, "failed": 1}
        counts = check_counts("reopen", row, 4)
        self.assertEqual((counts["successful"], counts["notSuccessful"]), (3, 1))
        self.assertEqual(counts["unreported"], 0)
        for key, bad in (("successful", 4), ("failed", True), ("warmup", 4),
                         ("firstRowNs", timing), ("failureExamples", []),
                         ("warmupNs", [1, 2, 3, 4, None])):
            broken = deepcopy(row)
            broken["measurements"]["reopen"][key] = bad
            with self.subTest(key=key), self.assertRaises(Failure):
                check_counts("reopen", broken, 4)
        for key, bad in (("p50", 3), ("max", 1), ("raw", [True, 2, 3])):
            with self.subTest(key=key), self.assertRaises(Failure):
                distribution_ns(dict(timing, **{key: bad}), 3)
        with self.assertRaises(Failure):
            distribution_ns(timing, 0)

    def test_first_row_cannot_follow_completion(self):
        t = {"raw": [1], "p50": 1, "p95": 1, "p99": 1, "max": 1}
        series = {"attempted": 1, "successful": 1, "failed": 0, "warmup": 5,
                  "warmupFailed": 0, "failureExamples": [], "latencyNs": t,
                  "firstRowNs": None}
        first = {"raw": [2], "p50": 2, "p95": 2, "p99": 2, "max": 2}
        row = {"measurements": {"pinnedRead": dict(series, firstRowNs=first),
                                "shortWrite": series}, "failed": 0}
        with self.assertRaises(Failure):
            check_counts("concurrent", row, 1)

    def test_killed_worker_leaves_requested_denominator_and_incomplete_state(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            db = root / "graph.pavo"
            db.write_bytes(b"fake")
            marker = workload.state(db, signature("small", "uniform"))
            (root / "workload-input.json").write_text(json.dumps(marker), encoding="utf-8")
            args = SimpleNamespace(scale="small", distribution="uniform", stage="read",
                                   worker=Path(sys.executable), revision="fixture",
                                   external_limit_bytes=1 << 28, limit_context="test",
                                   timeout=5, samples=1000)
            states = []
            killed = ({"exit": -9}, b"", "worker terminated")
            with patch.object(workload, "execute", return_value=killed) as execute:
                report = workload.exercise(args, root, lambda data: states.append(data["status"]))
                self.assertEqual(report["status"], "failed")
                self.assertEqual(states[0], "running")
                self.assertEqual(report["stages"]["read"]["process"]["exit"], -9)
                self.assertEqual(report["totals"]["planned"], 6000)
                self.assertEqual(report["totals"]["reportedAttempts"], 0)
                self.assertEqual(report["totals"]["unreported"], 6000)
                self.assertEqual(report["totals"]["notSuccessful"], 6000)
                db.write_bytes(b"changed")
                report = workload.exercise(args, root, lambda _: None)
                self.assertIn("digest", report["stages"]["read"]["error"])
                self.assertEqual(execute.call_count, 1)

    def test_invalid_seed_output_cannot_publish_a_fixture(self):
        seed = dict(stage="legacy-seed", input=signature("small", "uniform"),
                    hasIndexes=False, logicalBytes=1)
        payload = json.dumps(seed).encode()
        for field in (rb'"s\u0074age":"other"', rb'"bad":"\ud800"', b'"bad":NaN'):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp) / "db"
                report = Path(tmp) / "result.json"
                args = ["--stage", "seed", "--workspace", str(root), "--seed-worker", __file__,
                        "--report", str(report), "--revision", "fixture"]

                def worker(command, cwd, *, timeout):
                    (cwd / "graph.pavo").write_bytes(b"fixture")
                    return {"exit": 0}, b"{" + field + b"," + payload[1:], ""

                with patch.object(workload, "execute", worker), redirect_stdout(io.StringIO()), \
                        redirect_stderr(io.StringIO()):
                    self.assertEqual(workload.main(args), 1)
                data = json.loads(report.read_bytes())
                item = data["stages"]["seed"]
                self.assertEqual((data["status"], item["status"]), ("failed", "failed"))
                self.assertEqual(item["process"]["exit"], 0)
                self.assertNotIn("worker", item)
                self.assertFalse((root / "workload-input.json").exists())

    def test_duplicate_marker_stops_replay_before_execution(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(workload, "execute") as execute:
            root = Path(tmp)
            db = root / "graph.pavo"
            db.write_bytes(b"fixture")
            spec = signature("small", "uniform")
            valid = json.dumps(workload.state(db, spec)).encode()
            (root / "workload-input.json").write_bytes(b'{"sha256":"other",' + valid[1:])
            with self.assertRaises(ValueError):
                workload.run_stage(None, "read", {}, root, spec)
            execute.assert_not_called()

    def test_existing_workspace_is_not_replaced(self):
        with tempfile.TemporaryDirectory() as root:
            original = Path(root) / "graph.pavo"
            original.write_bytes(b"existing")
            with self.assertRaises(FileExistsError):
                workload.main(["--workspace", root, "--stage", "seed"])
            self.assertEqual(original.read_bytes(), b"existing")

    def test_write_delta_excludes_stdout_and_keeps_the_first_commit(self):
        timing = {"raw": [1, 2], "p50": 1, "p95": 2, "p99": 2, "max": 2}
        series = {"attempted": 2, "successful": 2, "failed": 0, "warmup": 5,
                  "warmupFailed": 0, "failureExamples": [], "latencyNs": timing,
                  "warmupNs": [42, 2, 3, 4, 5], "firstRowNs": None}
        result = {"measurements": {"pinnedRead": dict(series, firstRowNs=timing),
                                   "shortWrite": series}, "failed": 0,
                  "writerCopyBytes": 100, "smallShortest": {"targets": 4}}
        spec = signature("small", "uniform")
        worker = {"stage": "concurrent", "input": spec, "requestedSamples": 2, "result": result}
        file = {"bytes": 100, "sha256": "fixture"}
        item = {"worker": worker, "counts": check_counts("concurrent", result, 2),
                "status": "complete", "fileBefore": file, "fileAfter": file,
                "stdoutBytes": 50, "executableSha256": "a",
                "process": {"exit": 0, "writeBytes": 1250, "ioSource": "same"}}
        before = {"stages": {"concurrent": item}, "samples": 2, "os": "system",
                  "architecture": "64", "lockSha256": "lock", "input": spec,
                  "externalLimitBytes": None, "externalLimitContext": None}
        with self.assertRaises(Failure):
            compare([before], [before])
        after = deepcopy(before)
        changed = after["stages"]["concurrent"]
        changed.update(executableSha256="b", stdoutBytes=80)
        changed["process"]["writeBytes"] = 1210
        summary = compare([before], [after])
        self.assertEqual(summary["before"]["medians"]["firstCommitNs"], 42)
        self.assertEqual(summary["normalizedDeltaBytesPerCommit"], -10)
        changed["process"]["ioSource"] = "different"
        with self.assertRaises(Failure):
            compare([before], [after])


if __name__ == "__main__":
    unittest.main()
