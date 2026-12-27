"""Verify scope, completeness and percentile calculations."""
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from refresh_index import _query_digest, _reference_order, _reference_rankings, main, summarize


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

    def test_invalid_worker_json_keeps_only_process_evidence(self):
        raw = json.dumps(self.report, separators=(",", ":")).encode()
        duplicate = raw.replace(b'"seq":2,', rb'"seq":999,"\u0073eq":2,', 1)
        self.assertEqual(json.loads(duplicate), self.report)
        stats = dict(exit=0, writeBytes=123, ioSource="test")
        for invalid in (duplicate, b'{"extra":1e999,' + raw[1:], b'{"extra":NaN,' + raw[1:],
                        rb'{"extra":"\ud800",' + raw[1:]):
            with self.subTest(data=invalid[:100]), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "report.json"
                argv = ["refresh_index", "--worker", __file__, "--report", str(path),
                        "--revision", "a" * 40]
                with patch("sys.argv", argv), patch("sys.stdout", StringIO()), \
                        patch("refresh_index.subprocess.check_output", return_value="a" * 40), \
                        patch("refresh_index.platform.platform", return_value="test"), \
                        patch("refresh_index.execute", return_value=(stats, invalid, "")):
                    self.assertEqual(main(), 1)
                report = json.loads(path.read_bytes())
                json.dumps(report, allow_nan=False)
                self.assertEqual(report["status"], "failed")
                self.assertEqual(report["process"], stats)
                self.assertTrue(report["error"])
                self.assertNotIn("measurement", report)
                self.assertNotIn("summary", report)

    def test_driver_rejects_other_sizes_before_running(self):
        argv = ["refresh_index", "--worker", __file__, "--report", "unused", "--suppliers", "256"]
        with patch("sys.argv", argv), patch("sys.stderr", StringIO()), patch("refresh_index.execute") as run:
            with self.assertRaises(SystemExit) as exc:
                main()
            self.assertEqual(exc.exception.code, 2)
            run.assert_not_called()

    def shared_queries(self, size):
        m = self.profile(size)
        m.update(version=3, widths=[16, 64, 256], querySeed=20261226, querySha256=_query_digest())
        rankings = _reference_rankings(size)
        for sample in m["samples"]:
            sample["windowNs"] += 50
            sample["stages"] = dict(commitNs=200, staleNs=1, replayNs=4, projectNs=9,
                                    searchNs=13, extractNs=1, embeddingsNs=2, lexicalNs=1,
                                    hnswNs=8, finalizeNs=1, inferNs=5, finishNs=4,
                                    communitiesNs=3, publishNs=1)
            sample["trials"] = []
            for i in range(8):
                seq = sample["seq"]
                visible = next(rankings)
                expected = visible[:10]
                runs = [
                    dict(ef=16, ns=(seq - 2) * 8 + i + 1, ids=visible[2:12],
                         steps=1000 + seq, chargedBytes=5000 + i),
                    dict(ef=64, ns=22, ids=visible[1:11], steps=2000, chargedBytes=6000),
                    dict(ef=256, ns=33, ids=expected[:], steps=3000, chargedBytes=7000),
                    dict(ef=None, ns=44, ids=expected[:], steps=4000, chargedBytes=8000),
                ]
                sample["trials"].append(dict(authorityNs=55, expected=expected[:],
                                             runs=runs[i % 4:] + runs[:i % 4]))
        return m

    def test_reference_rows_are_lazy_independent_and_reused_across_reports(self):
        _reference_order.cache_clear()
        self.addCleanup(_reference_order.cache_clear)
        small = _reference_rankings(128)
        large = _reference_rankings(1280)
        self.assertEqual(_reference_order.cache_info().currsize, 0)
        first = next(small)
        self.assertEqual(len(first), 111)
        self.assertEqual(_reference_order.cache_info().misses, 1)
        expected = first[:]
        first.clear()
        self.assertEqual(len(next(large)), 1119)
        again = _reference_rankings(128)
        self.assertEqual(next(again), expected)
        self.assertEqual(next(again), next(small))
        self.assertEqual(_reference_order.cache_info().misses, 3)
        self.assertEqual(_reference_order.cache_info().hits, 2)
        for _ in range(7):
            last = next(small)
        self.assertIn(1, last)  # The second ACL change made this supplier public.
        self.assertNotIn(1, expected)

    def test_reference_rejects_unsupported_sizes_even_after_cache_hit(self):
        self.assertEqual(next(_reference_rankings(128)), next(_reference_rankings(128)))
        for size in (128.0, True, 1, 256, 1281, None, []):
            with self.subTest(size=size), self.assertRaisesRegex(ValueError, "invalid reference size"):
                next(_reference_rankings(size))

    def test_widths_are_recomputed_from_visible_identities(self):
        for size in (128, 1280):
            m = self.shared_queries(size)
            profile = summarize(m, size, True)
            self.assertEqual(profile["matches"], 1800)
            self.assertEqual(profile["exactP95Ns"], 44)
            self.assertEqual(profile["exactStepsP95"], 4000)
            self.assertEqual(profile["exactChargedBytesP95"], 8000)
            self.assertEqual(profile["authorityP95Ns"], 55)
            self.assertEqual(profile["windowP95Ns"], 74)
            self.assertEqual(profile["phaseP95Ns"]["commitNs"], 200)
            self.assertEqual(profile["phaseP95Ns"]["hnswNs"], 8)
            self.assertEqual(profile["widths"], [
                dict(ef=16, p95Ns=190, stepsP95=1025, chargedBytesP95=5007,
                     matches=1600, recallAt10=.8, denominator=2000),
                dict(ef=64, p95Ns=22, stepsP95=2000, chargedBytesP95=6000,
                     matches=1800, recallAt10=.9, denominator=2000),
                dict(ef=256, p95Ns=33, stepsP95=3000, chargedBytesP95=7000,
                     matches=2000, recallAt10=1., denominator=2000),
            ])
            with self.assertRaises(ValueError):
                summarize(m, size, False)
            with self.assertRaises(ValueError):
                summarize(self.profile(size), size, True)
            with self.assertRaises(ValueError):
                summarize(m, size, 1)
            with self.assertRaises(ValueError):
                summarize(self.profile(size), size, 0)

    def test_v3_keeps_zero_ticks_but_requires_timed_refresh_windows(self):
        m = self.shared_queries(128)
        sample = m["samples"][-1]
        sample["stages"].update(commitNs=0, staleNs=0, finalizeNs=0)
        trial = sample["trials"][-1]
        trial["authorityNs"] = 0
        for run in trial["runs"]:
            run["ns"] = 0
        # Replacing 200 with 0 changes the 190th smallest value from 190 to 189.
        self.assertEqual(summarize(m)["widths"][0]["p95Ns"], 189)

        sample["stages"] = dict.fromkeys(sample["stages"], 0)
        sample["stages"]["commitNs"] = 1  # outside the lag window
        for window in (0, 100):
            sample["windowNs"] = window
            with self.subTest(window=window), self.assertRaisesRegex(ValueError, "timing window"):
                summarize(m)
        for legacy in (self.report, self.profile(128)):
            for sample in legacy["samples"]:
                sample["windowNs"] = 0
            self.assertEqual(summarize(legacy)["windowP95Ns"], 0)

    def test_v3_rejects_individual_untimed_series(self):
        m = self.shared_queries(128)
        for key in ("commitNs", "replayNs", "hnswNs", "publishNs", "authorityNs",
                    "exact", "ef=16", "ef=64", "ef=256"):
            bad = deepcopy(m)
            for sample in bad["samples"]:
                if key in sample["stages"]:
                    sample["stages"][key] = 0
                    continue
                for trial in sample["trials"]:
                    if key == "authorityNs":
                        trial[key] = 0
                    else:
                        for run in trial["runs"]:
                            if key == ("exact" if run["ef"] is None else f"ef={run['ef']}"):
                                run["ns"] = 0
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "duration for " + key):
                summarize(bad)

    def test_inconsistent_or_downgraded_profiles_fail(self):
        m = self.shared_queries(128)
        for key, value in (("querySeed", 42), ("querySha256", "a" * 64),
                           ("version", 2), ("widths", [16., 64, 256])):
            with self.subTest(key=key), self.assertRaises(ValueError):
                summarize(dict(m, **{key: value}))
        for key, value in (("staleNs", -1), ("replayNs", True), ("extractNs", 2),
                           ("communitiesNs", 4), ("projectNs", 100), ("hnswNs", 0.5)):
            bad = deepcopy(m)
            bad["samples"][0]["stages"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                summarize(bad)
        for change in (
                lambda t: t["runs"].pop(),
                lambda t: t["runs"].reverse(),
                lambda t: t["runs"][3].pop("ef"),
                lambda t: t["runs"][0]["ids"].reverse(),
                lambda t: t["runs"][2]["ids"].reverse(),
                lambda t: t["runs"][3]["ids"].reverse(),
                lambda t: t["runs"][1].update(ids=t["expected"][:]),
                lambda t: t["runs"][1].update(ns=False),
                lambda t: t["runs"][1].pop("steps"),
                lambda t: t["runs"][2].update(steps=2_000_001),
                lambda t: t["runs"][2].update(steps=0),
                lambda t: t["runs"][0].update(steps=1),
                lambda t: t["runs"][3].update(steps=16),  # only the query
                lambda t: t["runs"][0].update(chargedBytes=False),
                lambda t: t["runs"][1].update(chargedBytes=1),
                lambda t: t["runs"][3].update(chargedBytes=16 * 8),
                lambda t: t["runs"][3].update(chargedBytes=128 * 1024 * 1024 + 1),
                lambda t: t["runs"][0]["ids"].pop(),
                lambda t: t.pop("authorityNs")):
            bad = deepcopy(m)
            change(bad["samples"][0]["trials"][0])
            with self.assertRaises(ValueError):
                summarize(bad)
        for n in (1, 8, 129, True, m["samples"][0]["trials"][0]["runs"][0]["ids"][1]):
            bad = deepcopy(m)
            bad["samples"][0]["trials"][0]["runs"][0]["ids"][0] = n
            with self.subTest(n=n), self.assertRaises(ValueError):
                summarize(bad)

    def test_matching_but_incorrect_authority_and_cache_are_rejected(self):
        m = self.shared_queries(128)
        trial = m["samples"][0]["trials"][0]
        # All reports agree on a valid, ordered but non-optimal set.
        trial["expected"] = trial["runs"][0]["ids"][:]
        for run in trial["runs"][2:]:
            run["ids"] = trial["expected"][:]
        with self.assertRaisesRegex(ValueError, "independent cosine"):
            summarize(m)

    def test_profile_driver_requires_requested_mode_and_peak(self):
        m = self.shared_queries(128)
        for peak, data, status in ((128, m, "pass"), (0, m, "failed"),
                                   (128, self.profile(128), "failed")):
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "report.json"
                argv = ["refresh_index", "--worker", __file__, "--report", str(path),
                        "--profile", "--revision", "a" * 40]
                stats = dict(exit=0, writeBytes=123, ioSource="test",
                             seconds=4.1, peakRssBytes=peak, rssSource="test")
                with patch("sys.argv", argv), patch("sys.stdout", StringIO()), \
                        patch("refresh_index.subprocess.check_output", return_value="a" * 40), \
                        patch("refresh_index.platform.platform", return_value="test"), \
                        patch("refresh_index.execute", return_value=(stats, json.dumps(data), "")) as run:
                    self.assertEqual(main(), int(status == "failed"))
                self.assertEqual(run.call_args.args[0][2:], [128, "--profile"])
                report = json.loads(path.read_text(encoding="utf-8"))
                self.assertEqual(report["plannedWidths"], [16, 64, 256])
                self.assertEqual(report["status"], status)
