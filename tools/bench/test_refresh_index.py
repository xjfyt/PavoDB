"""Verify scope, completeness and percentile calculations."""
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from refresh_index import main, summarize


class SupplierReport(unittest.TestCase):
    def setUp(self):
        self.report = dict(
            version=1, seed=42, k=10, ef=64, page=4,
            samples=[dict(seq=i, documents=111 + i % 2, windowNs=27 - i, overlap=[9]*8)
                     for i in range(2, 27)],
            recovered=dict(checkpoint=dict(seq=26), documents=111, dimension=16,
                           view=dict(principal="guest"), lexical=26, vector=26,
                           reasoning=26, communities=26),
            sourceBytes=1234, replicaBytes=2345, restoredBytes=3456, recoveryNs=500)

    def test_metrics(self):
        actual = summarize(self.report)
        self.assertEqual(actual["windowP95Ns"], 24)
        self.assertEqual(actual["matches"], 1800)
        self.assertEqual(actual["recallAt10"], .9)

    def test_incomplete_or_invalid(self):
        for key, value in (("seq", 1), ("documents", 112), ("windowNs", -1),
                           ("overlap", [10]*7), ("overlap", [11]*8)):
            bad = deepcopy(self.report)
            bad["samples"][0][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                summarize(bad)
        for changes in (dict(samples=self.report["samples"][:-1]), dict(recoveryNs=0),
                        dict(recovered=dict(self.report["recovered"], communities=25))):
            with self.assertRaises(ValueError):
                summarize(dict(self.report, **changes))

    def profile(self, suppliers):
        visible = suppliers - suppliers // 8

        def checkpoint(seq):
            return dict(seq=seq, stream="suppliers", digest=f"{seq:064x}")

        def coverage(seq, documents):
            return dict(format=1, checkpoint=checkpoint(seq), documents=documents, dimension=16,
                        view=dict(principal="guest", validAt=1, knownAt=1),
                        rules=dict(version=1, enabled=["subClass", "subProperty", "domain", "range"]),
                        lexical=seq, vector=seq, reasoning=seq, communities=seq)

        m = deepcopy(self.report)
        for sample in m["samples"]:
            sample["documents"] = visible - 1 + sample["seq"] % 2
        m.update(version=2, suppliers=suppliers, initial=coverage(1, visible),
                 receipts=[dict(written=True, checkpoint=checkpoint(i)) for i in range(1, 27)],
                 recovered=coverage(26, visible - 1), queries=200, matches=1800, denominator=2000,
                 replay=[checkpoint(i) for i in (1, 5, 9, 13, 17, 21, 25, 26)],
                 duplicateReplay=dict(written=False, checkpoint=checkpoint(26)))
        return m

    def test_both_sizes_and_legacy_profile(self):
        legacy = summarize(self.report, 128)
        self.assertEqual(legacy["denominator"], 2000)
        for size in (128, 1280):
            m = self.profile(size)
            self.assertEqual(summarize(m), legacy)
            self.assertEqual(summarize(m, size), legacy)
            with self.assertRaises(ValueError):
                summarize(m, 1280 if size == 128 else 128)
        with self.assertRaises(ValueError):
            summarize(self.report, 1280)
        for m in (self.profile(256), dict(self.report, suppliers=1280),
                  dict(self.profile(128), version=1), dict(self.profile(128), suppliers=1280)):
            with self.assertRaises(ValueError):
                summarize(m)

    def test_missing_measurements_cannot_pass(self):
        def at(root, path):
            for key in path:
                root = root[key]
            return root

        report = self.profile(1280)
        for path in ((), ("samples", 24), ("receipts", 0), ("receipts", 25, "checkpoint"),
                     ("initial",), ("recovered",), ("recovered", "view"), ("recovered", "rules"),
                     ("replay", 3), ("duplicateReplay",)):
            for key in at(report, path):
                bad = deepcopy(report)
                del at(bad, path)[key]
                with self.subTest(path=path, key=key), self.assertRaises(ValueError):
                    summarize(bad)

    def test_wrong_replay_scope_or_query_totals(self):
        for path, value in (
                (("version",), True), (("suppliers",), 1280.0), (("matches",), 1799),
                (("queries",), 199), (("denominator",), 1990), (("samples", 0, "seq"), 2.0),
                (("samples", 1, "documents"), 1119), (("samples", 24, "overlap", 0), 10),
                (("initial", "documents"), 112), (("recovered", "documents"), 1120),
                (("recovered", "checkpoint", "digest"), "a" * 64),
                (("recovered", "view", "knownAt"), 26), (("recovered", "rules", "enabled"), []),
                (("receipts", 1, "written"), 1), (("receipts", 1, "checkpoint", "seq"), 1),
                (("receipts", 1, "checkpoint", "stream"), "other"),
                (("receipts", 1, "checkpoint", "digest"), f"{1:064x}"),
                (("replay", 0, "seq"), True), (("replay", 4, "digest"), "b" * 64),
                (("duplicateReplay", "written"), True), (("duplicateReplay", "checkpoint", "seq"), 25)):
            bad = self.profile(1280)
            target = bad
            for key in path[:-1]:
                target = target[key]
            target[path[-1]] = value
            with self.subTest(path=path), self.assertRaises(ValueError):
                summarize(bad)
        for key in ("receipts", "replay"):
            bad = self.profile(1280)
            bad[key].pop()
            with self.assertRaises(ValueError):
                summarize(bad)

    def test_driver_forwards_selected_size_and_checks_returned_profile(self):
        for size, measurement, status in ((None, self.report, "pass"), (128, self.profile(128), "pass"),
                                          (1280, self.profile(1280), "pass"), (1280, self.report, "failed"),
                                          (None, self.profile(1280), "failed")):
            with self.subTest(size=size, status=status), tempfile.TemporaryDirectory() as root:
                path = Path(root) / "report.json"
                argv = ["refresh_index", "--worker", __file__, "--report", str(path),
                        "--revision", "a" * 40]
                if size is not None:
                    argv.extend(["--suppliers", str(size)])
                stats = dict(exit=0, writeBytes=123, ioSource="test")
                with patch("sys.argv", argv), patch("sys.stdout", StringIO()), \
                        patch("refresh_index.subprocess.check_output", return_value="a" * 40), \
                        patch("refresh_index.platform.platform", return_value="test"), \
                        patch("refresh_index.execute", return_value=(stats, json.dumps(measurement), "")) as run:
                    self.assertEqual(main(), int(status == "failed"))
                self.assertEqual(run.call_args.args[0][2:], [] if size is None else [size])
                report = json.loads(path.read_text(encoding="utf-8"))
                self.assertEqual(report["plannedSuppliers"], size or 128)
                self.assertEqual(report["plannedQueries"], 200)
                self.assertEqual(report["status"], status)
                self.assertEqual("summary" in report, status == "pass")

    def test_driver_rejects_other_sizes_before_running(self):
        argv = ["refresh_index", "--worker", __file__, "--report", "unused", "--suppliers", "256"]
        with patch("sys.argv", argv), patch("sys.stderr", StringIO()), patch("refresh_index.execute") as run:
            with self.assertRaises(SystemExit) as exc:
                main()
            self.assertEqual(exc.exception.code, 2)
            run.assert_not_called()
