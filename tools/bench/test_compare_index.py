"""Keep the cross-version index check sensitive to bytes, order and partial reports."""
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bench import Failure
import compare_index as compare


def fixture(mode="build"):
    samples = [0, 100, 100] * 48 if mode == "build" else []
    rows = []
    for _ in range(48):
        for kind in compare.MODES:
            a, b = (None, 1.0) if kind.startswith("ef") else (1.0, None)
            rows.append([[i, 1.0, a, b] for i in range(1, 11)])
    return dict(documents=112, mode=mode, rows=rows, searchNs=[samples[:] for _ in range(5)],
                buildNs=[10] * 5 if mode == "build" else [])


class IndexComparison(unittest.TestCase):
    def test_invalid_report_and_timings(self):
        for change in [
                lambda r: r.update(documents=True),
                lambda r: r.update(mode="load"),
                lambda r: r["rows"].pop(),
                lambda r: r["rows"][0].pop(),
                lambda r: r["rows"][0][0].__setitem__(0, 2),
                lambda r: r["rows"][0][0].__setitem__(0, 113),
                lambda r: r["rows"][0][0].__setitem__(1, False),
                lambda r: r["rows"][0][0].__setitem__(3, float("inf")),
                lambda r: r["rows"][0][0].__setitem__(2, 0.0),
                lambda r: r["searchNs"].pop(),
                lambda r: r["searchNs"][1].pop(),
                lambda r: r["searchNs"][2].__setitem__(1, True),
                lambda r: r["searchNs"][3].__setitem__(0, -1),
                lambda r: r.update(buildNs=[0] * 5)]:
            r = fixture()
            change(r)
            with self.assertRaises(Failure):
                compare.measure(r, 112, "build")
        with self.assertRaises(Failure):
            compare.measure(dict(fixture("load"), buildNs=[1]), 112, "load")

    def run_pair(self, fault=None):
        called = []

        def probe(cmd, **kwargs):
            side, n, mode, index, report = cmd
            called.append((side, mode))
            self.assertEqual(n, "112")
            result = fixture(mode)
            if mode == "build":
                self.assertIn(side, index.stem)
                index.write_bytes(b"changed" if side == "candidate" and fault == "file" else b"same")
            else:
                self.assertNotIn(side, index.stem)
                self.assertEqual(index.read_bytes(), b"same")
                if fault == "modified":
                    index.write_bytes(b"read with a mutation")
                if fault == "ranks":
                    result["rows"][32].reverse()
                if fault == "score":
                    result["rows"][4][0][1] = 0.99
            report.write_text(json.dumps(result), encoding="utf-8")

        with TemporaryDirectory() as temp, patch.object(compare.subprocess, "run", side_effect=probe):
            bins = {k: k for k in compare.SIDES}
            result = compare.compare_size(Path(temp), bins, 112, 2)
        self.assertEqual(called, [(k, "build") for k in
                                  ("baseline", "candidate", "candidate", "baseline")] +
                                 [(k, "load") for k in compare.SIDES])
        return result

    def test_timed_builds_and_untimed_cross_reads(self):
        result = self.run_pair()
        self.assertEqual(result["common"]["indexBytes"], 4)
        for stats in result["summary"].values():
            self.assertEqual(stats["build"]["count"], 10)
            for name in compare.MODES:
                self.assertEqual(stats[name], {"count": 288, "medianNs": 100, "p95Ns": 100})
        self.assertEqual(compare.distribution(list(range(1, 21)))["p95Ns"], 19)

    def test_comparison_includes_ties_scores_and_index_bytes(self):
        for change in ("file", "modified", "ranks", "score"):
            with self.subTest(change=change), self.assertRaises(Failure):
                self.run_pair(change)

    def test_rejects_non_hash_revision_before_git(self):
        with patch.object(compare.subprocess, "check_output") as git:
            for bad in ("", "--help", "abcdef", "HEAD~1", "x" * 40, "c" * 41):
                with self.assertRaises(Failure):
                    compare.revision(bad)
            git.assert_not_called()
