"""Verify scope, completeness and percentile calculations."""
from copy import deepcopy
import unittest

from refresh_index import summarize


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
