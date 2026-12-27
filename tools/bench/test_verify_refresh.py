"""Offline checks on four independently valid v3 refresh reports."""
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench import Failure, fingerprint
from refresh_index import summarize
import test_refresh_index as fixture
from verify_refresh import main, review


class ReviewRefresh(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = fixture.SupplierReport()
        source.setUp()
        m = source.shared_queries(128)
        process = dict(exit=0, seconds=2.0, readBytes=900000, writeBytes=4000000,
                       peakRssBytes=2**24, ioSource="GetProcessIoCounters transfer counts",
                       rssSource="PeakWorkingSetSize", cpuSource="GetProcessTimes",
                       userCpuSeconds=.3, systemCpuSeconds=.1)
        lock = fingerprint(Path(fixture.__file__).resolve().parents[2] / "Cargo.lock")
        cls.reports = []
        for i, (side, ns) in enumerate(zip("abba", (100, 50, 450, 300))):
            for sample in m["samples"]:
                sample["windowNs"] = ns
            size = len(json.dumps(m, separators=(",", ":")).encode()) + 1
            process["streamFileBytes"] = dict(stdin=0, stdout=size, stderr=0, total=size)
            report = dict(status="pass", plannedSuppliers=128, plannedUpdates=25, plannedQueries=200,
                          plannedWidths=[16, 64, 256], querySeed=20261226, lockSha256=lock,
                          platform="Windows-10-10.0.26300-SP0", revision=side * 40, sha256=side * 64,
                          started=f"2026-12-27T00:00:{i}0+00:00", process=process,
                          measurement=m, summary=summarize(m, 128, True))
            cls.reports.append(json.dumps(report).encode())

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.files = [Path(temp.name) / f"{i}.json" for i in (2, 3, 0, 1)]
        for path, raw in zip(self.files, self.reports):
            path.write_bytes(raw)
        a, b, c, d = self.files
        self.a, self.b = [d, a], [b, c]  # Neither filename nor argument order defines a pair.

    def reject(self, a, b):
        with self.assertRaises((Failure, ValueError, KeyError, TypeError)):
            review(a, b, 2, 128)

    def test_pair_by_time_in_both_directions(self):
        for a, b, side, paired, ratio, worst in (
                (self.a, self.b, "baseline", 1, 1.25, 2),
                (self.b, self.a, "candidate", 4 / 3, .8, 1)):
            result = review(a, b, 2, 128)
            self.assertEqual((result["pairs"], result["suppliers"], result["firstSide"]), (2, 128, side))
            metrics = result["metrics"]
            for key in ("windowP95Ns", "windowNs"):
                m = metrics[key]
                self.assertAlmostEqual(m["pairedRatio"], paired)
                self.assertAlmostEqual(m["medianRatio"], ratio)
                self.assertEqual((m["fasterPairs"], m["worstPair"]), (1, worst))
            for key in ("communitiesNs", "exactP95Ns", "peakRssBytes"):
                self.assertEqual(metrics[key]["pairedRatio"], 1)

    def test_missing_repeated_or_duplicate_fields(self):
        self.reject(self.a[:-1], self.b)
        self.reject(self.a, self.b[:1] * 2)
        self.files[0].write_bytes(rb'{"st\u0061tus":"failed",' + self.reports[0][1:])
        self.reject(self.a, self.b)

    def test_clock_order_overlap_and_identity(self):
        for changes in (dict(started="2026-12-27T00:00:35+00:00"),  # ABAB
                        dict(started="2026-12-27T00:00:11+00:00"),  # overlap
                        dict(started="2026-12-27T00:00:20"),
                        dict(platform="different"), dict(revision="c" * 40),
                        dict(sha256="d" * 64), dict(lockSha256="e" * 64)):
            raw = dict(json.loads(self.reports[2]), **changes)
            self.files[2].write_text(json.dumps(raw), encoding="utf-8")
            with self.subTest(changes=changes):
                self.reject(self.a, self.b)
        for i in (1, 2):
            raw = dict(json.loads(self.reports[i]), sha256="a" * 64)
            self.files[i].write_text(json.dumps(raw), encoding="utf-8")
        self.reject(self.a, self.b)  # Different revisions, same executable.

    def test_recompute_summary_and_compare_raw_non_timing_fields(self):
        for change in ("summary", "digest", "chargedBytes", "ids"):
            raw = json.loads(self.reports[1])
            m = raw["measurement"]
            trial = m["samples"][0]["trials"][0]
            run = trial["runs"][0]
            if change == "summary":
                raw["summary"]["windowP95Ns"] += 1
            elif change == "digest":
                m["receipts"][1]["checkpoint"]["digest"] = "f" * 64
            elif change == "chargedBytes":
                run["chargedBytes"] -= 1
            else:
                run["ids"][0] = trial["expected"][1]  # Same overlap, different nearest ID.
            if change != "summary":
                self.assertEqual(summarize(m, 128, True), raw["summary"])
            self.files[1].write_text(json.dumps(raw), encoding="utf-8")
            with self.subTest(change=change):
                self.reject(self.a, self.b)

    def test_zero_percentile_keeps_both_pairs(self):
        raw = json.loads(self.reports[0])
        m = raw["measurement"]
        for sample in m["samples"]:
            for trial in sample["trials"]:
                for run in trial["runs"]:
                    if run["ef"] is None:
                        run["ns"] = 0
        m["samples"][0]["trials"][0]["runs"][-1]["ns"] = 44
        raw["summary"] = summarize(m, 128, True)
        self.assertEqual(raw["summary"]["exactP95Ns"], 0)
        size = len(json.dumps(m, separators=(",", ":")).encode()) + 1
        raw["process"]["streamFileBytes"].update(stdout=size, total=size)
        self.files[0].write_text(json.dumps(raw), encoding="utf-8")
        metric = review(self.a, self.b, 2, 128)["metrics"]["exactP95Ns"]
        self.assertEqual(metric["baselineMedian"], 22)
        for key in ("pairedRatio", "worstPair", "worstRatio"):
            self.assertIsNone(metric[key])

    def test_command_reads_quoted_globs_and_stops_on_missing_pattern(self):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            for tag, paths in (("left", self.a), ("right", self.b)):
                for i, p in enumerate(paths):
                    (folder / f"{tag}-{i}.json").write_bytes(p.read_bytes())
            args = ["verify_refresh", "--pairs", "2", "--suppliers", "128",
                    "--baseline", str(folder / "left-*.json"),
                    "--candidate", str(folder / "right-*.json")]
            with patch("sys.argv", args), patch("sys.stdout", new_callable=StringIO) as out:
                main()
            result = json.loads(out.getvalue())
            self.assertEqual(result["metrics"]["windowP95Ns"]["pairedRatio"], 1)
            self.assertEqual([row["ef"] for row in result["common"]["widths"]], [16, 64, 256])
            with patch("sys.argv", args + [str(folder / "missing*.json")]), patch("sys.stderr", StringIO()):
                with self.assertRaises(SystemExit) as error:
                    main()
                self.assertEqual(error.exception.code, 2)

    def test_process_and_plan_must_match_profile(self):
        for field, change in (("exit", False), ("seconds", 0), ("peakRssBytes", -1),
                              ("writeBytes", True), ("rssSource", "changed")):
            raw = json.loads(self.reports[0])
            raw["process"][field] = change
            self.files[0].write_text(json.dumps(raw), encoding="utf-8")
            with self.subTest(field=field):
                self.reject(self.a, self.b)
        for field, change in (("plannedSuppliers", 1280), ("status", "failed"),
                              ("plannedUpdates", 24), ("plannedWidths", [16, 64])):
            raw = dict(json.loads(self.reports[0]), **{field: change})
            self.files[0].write_text(json.dumps(raw), encoding="utf-8")
            with self.subTest(field=field):
                self.reject(self.a, self.b)


if __name__ == "__main__":
    unittest.main()
