"""A failed or mismatched worker must never improve the measured denominator."""
import json
from pathlib import Path
import tempfile
import unittest

from bench import Failure
from test_workload_point import payload
from workload_matrix import (DISTRIBUTIONS, IDENTITY, SAMPLES, check_stage, check_targets, group_key,
                             pairwise_unique, schedule, summarize)
from workload_report import SIZES, empty_counts, signature, validate


def point_report(scale, skew):
    spec = signature(scale, skew)
    worker = payload()
    worker.update(input=spec, requestedSamples=SAMPLES)
    result = worker["result"]
    key = spec["nodes"]
    score = 1_000_000 + key
    row = {"_id": key, "_label": "V", "id": key, "score": score}
    result["point"].update(key=key, initialScore=score, finalScore=score + SAMPLES + 5,
                           recordBytes=len(json.dumps(row, separators=(",", ":"))))
    for series in result["measurements"].values():
        series.update(attempted=SAMPLES, successful=SAMPLES)
        series["latencyNs"]["raw"] = [3] * SAMPLES
    file = dict(input=spec, bytes=1000, sha256="a" * 64)
    counts = validate("point", worker, spec, SAMPLES, 1000)
    stage = dict(status="complete", counts=counts, executableSha256="e" * 64,
                 process=dict(exit=0, peakRssBytes=9000, readBytes=8000, writeBytes=1000),
                 fileBefore=file, fileAfter=file, worker=worker)
    report = dict.fromkeys(IDENTITY, "test")
    report.update(status="complete", input=spec, samples=SAMPLES, smokeOnly=False,
                  externalLimitBytes=10000, finishedUtc="test", totals=counts,
                  stages={"point": stage})
    return report


class Matrix(unittest.TestCase):
    def test_all_six_groups_exactly_once(self):
        with tempfile.TemporaryDirectory() as root:
            files = []
            for scale in SIZES:
                for skew in DISTRIBUTIONS:
                    path = Path(root) / f"{scale}-{skew}.json"
                    path.write_text(json.dumps(point_report(scale, skew)), encoding="utf-8")
                    files.append(path)
            summary = summarize(files, "point")
            self.assertEqual(summary["status"], "PASS")
            self.assertEqual(summary["totals"]["successful"], 12000)
            for bad in (files[:-1], files + [files[0]]):
                with self.assertRaises(Failure):
                    summarize(bad, "point")
            other = point_report("large", "long-tail")
            other["revision"] = "different"
            files[-1].write_text(json.dumps(other), encoding="utf-8")
            with self.assertRaises(Failure):
                summarize(files, "point")

    def test_unreported_worker_keeps_all_requests(self):
        report = point_report("large", "uniform")
        stage = report["stages"]["point"]
        del stage["worker"], stage["fileAfter"]
        stage["process"]["exit"] = -6
        stage.update(status="failed", error="no output", counts=empty_counts("point", SAMPLES))
        receipt = check_stage("point", stage, report["input"])
        self.assertEqual(receipt["counts"]["notSuccessful"], 2000)
        self.assertEqual(receipt["counts"]["reportedAttempts"], 0)
        stage["counts"]["unreported"] = 0
        with self.assertRaises(Failure):
            check_stage("point", stage, report["input"])

    def test_no_changed_or_mixed_inputs(self):
        with self.assertRaises(Failure):
            pairwise_unique([("status", "failed"), ("status", "complete")])
        for scale in SIZES:
            self.assertIn("concurrent", schedule(scale, "baseline"))
            self.assertNotIn("point", schedule(scale, "baseline"))
        with self.assertRaises(Failure):
            group_key(point_report("small", "uniform"), "baseline")
        for edit in ({"smokeOnly": True}, {"samples": 999}, {"externalLimitBytes": None},
                     {"status": "running"}):
            report = point_report("small", "uniform")
            report.update(edit)
            with self.assertRaises(Failure):
                group_key(report, "point")

    def test_targets_are_recomputed_from_the_validated_percentiles(self):
        graph = signature("medium", "long-tail")
        item = {"status": "complete"}
        row = {"operations": {"point": {"latencyNs": {"p95": 2_000_000}},
                              "twoHop": {"latencyNs": {"p95": 30_000_001}}}}
        check_targets("read", item, graph, row)
        self.assertEqual(row["provisionalTargets"],
                         {"pointP95AtMost2ms": True, "twoHopP95AtMost30ms": False})
        item["provisionalTargets"] = dict(row["provisionalTargets"])
        check_targets("read", item, graph, row)
        with self.assertRaises(Failure):
            check_targets("read", item, signature("large", "uniform"), row)
        for bad in (True, 0, None):
            item["provisionalTargets"]["twoHopP95AtMost30ms"] = bad
            with self.subTest(bad=bad), self.assertRaises(Failure):
                check_targets("read", item, graph, row)

    def test_declared_memory_comparison_uses_the_limit_of_its_own_stage(self):
        report = point_report("large", "uniform")
        report["externalLimitBytes"] = report["stages"]["point"]["worker"]["result"][
            "point"]["logicalBytes"]
        report["stages"]["point"]["logicalBytesExceedDeclaredLimit"] = True
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "input.json"
            path.write_text(json.dumps(report), encoding="utf-8")
            with self.assertRaisesRegex(Failure, "logical size comparison"):
                summarize([path], "point")

    def test_modified_measurement_cannot_pass(self):
        report = point_report("medium", "long-tail")
        stage = report["stages"]["point"]
        stage["fileAfter"] = dict(stage["fileBefore"], sha256="b" * 64)
        with self.assertRaises(Failure):
            check_stage("point", stage, report["input"])
        stage["fileAfter"] = stage["fileBefore"]
        stage["worker"]["result"]["measurements"]["shortWrite"]["latencyNs"]["p95"] = 4
        with self.assertRaises(Failure):
            check_stage("point", stage, report["input"])


if __name__ == "__main__":
    unittest.main()
