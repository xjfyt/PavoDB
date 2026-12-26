import copy
import unittest
from pathlib import Path
from unittest.mock import patch

from import_edges import CASES, compare, validate


class ImportEdgesTest(unittest.TestCase):
    def test_work_and_order_are_checked_before_timing(self):
        samples = [dict(case=key, rows=n, inserted=m, position=p, elapsedNs=123)
                   for key, (n, m, p) in CASES.items()]
        self.assertEqual(validate(dict(version=1, samples=samples)), dict.fromkeys(CASES, 123))
        for bad in (samples[1:], samples[::-1], samples + samples, None):
            with self.assertRaises(ValueError):
                validate(dict(version=1, samples=bad))
        for field, value in (("case", "out_star"), ("rows", 4095), ("position", False),
                             ("inserted", 0), ("elapsedNs", True), ("elapsedNs", 0)):
            bad = copy.deepcopy(samples)
            bad[0][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                validate(dict(version=1, samples=bad))

    def test_warmup_excluded_and_order_balanced(self):
        before, after = Path("before"), Path("after")
        with patch.object(Path, "read_bytes", return_value=b"example"), \
                patch("import_edges.sample", side_effect=[
                    dict.fromkeys(CASES, t) for t in (900, 800, 10, 4, 6, 14)
                ]) as run:
            report = compare(before, after, 2)
        self.assertEqual([call.args[0] for call in run.call_args_list],
                         [before, after, before, after, after, before])
        row = report["summary"]["two_existing"]
        self.assertEqual(row["medianNs"], dict(baseline=12, candidate=5))
        self.assertEqual(row["ratio"], 5 / 12)
