"""Check the four query probe reports without invoking a compiler or timer."""
import json
import unittest
from unittest.mock import patch

from bench import Failure
from compare_queries import compare_mode, measure
from compare_sessions import SIDES


EMPTY = [("none", 4000), ("short", 2400), ("longName", 1000), ("literalDollar", 1800)]
CASES = {"prepare": EMPTY, "execute": EMPTY,
         "reads": [("pointDirect", 2000), ("pointPrepared", 2000)],
         "page": [("pageDirect", 100), ("pagePrepared", 100)]}
MAX = 2**64 - 1
TIMES = [MAX, 23, 31, 5, 1, 60, 32, 50]


def fixture(mode):
    rows = []
    for name, count in CASES[mode]:
        usage = dict(steps=MAX, bytes=1) if name.endswith("Prepared") else None
        rows.append(dict(name=name, iterations=count, samplesNs=TIMES[:], usage=usage))
    return dict(mode=mode, cases=rows)


class QueryComparison(unittest.TestCase):
    def test_median_per_call_and_raw_samples(self):
        for mode, cases in CASES.items():
            expected = {name: dict(ns=31.5 / count, samplesNs=TIMES,
                                   usage=dict(steps=MAX, bytes=1) if name.endswith("Prepared") else None)
                        for name, count in cases}
            with self.subTest(mode=mode):
                self.assertEqual(measure(fixture(mode), mode), expected)

    def test_invalid_structure_order_and_counts(self):
        for change in [
                lambda r: r.update(extra=0), lambda r: r.update(mode="reads"),
                lambda r: r.update(cases=None), lambda r: r["cases"].reverse(),
                lambda r: r["cases"].pop(), lambda r: r["cases"].append(r["cases"][0]),
                lambda r: r["cases"][0].update(name="pagePrepared"),
                lambda r: r["cases"][0].update(extra=0), lambda r: r["cases"][0].pop("usage"),
                lambda r: r["cases"][0].update(iterations=99),
                lambda r: r["cases"][0].update(iterations=100.0),
                lambda r: r["cases"][1]["samplesNs"].pop(),
                lambda r: r["cases"][1]["samplesNs"].append(1),
                lambda r: r["cases"][0].update(usage=dict(steps=1, bytes=1)),
                lambda r: r["cases"][1].update(usage=None),
                lambda r: r["cases"][1]["usage"].pop("bytes"),
                lambda r: r["cases"][1]["usage"].update(extra=1)]:
            raw = fixture("page")
            change(raw)
            with self.subTest(raw=raw), self.assertRaises(Failure):
                measure(raw, "page")

    def test_positive_u64_only(self):
        for field in ("samplesNs", "steps", "bytes"):
            for invalid in (True, 1.0, "1", None, 0, -1, MAX + 1):
                raw = fixture("reads")
                row = raw["cases"][1]
                if field == "samplesNs":
                    row[field][0] = invalid
                else:
                    row["usage"][field] = invalid
                with self.subTest(field=field, invalid=invalid), self.assertRaises(Failure):
                    measure(raw, "reads")

    def test_pair_order_and_budget_changes(self):
        seen = []

        def reply(cmd, **kwargs):
            name, mode = cmd
            seen.append(name)
            sample = fixture(mode)
            # AB then BA. Compare the two paired ratios, not the two medians.
            elapsed = (10, 20, 10, 100)[len(seen) - 1]
            sample["cases"][1]["samplesNs"] = [elapsed] * 8
            if name == "candidate":
                sample["cases"][1]["usage"] = dict(steps=1, bytes=2)
            return json.dumps(sample).encode()

        with patch("compare_queries.subprocess.check_output", side_effect=reply):
            result = compare_mode(".", {s: s for s in SIDES}, "page", 2)
        self.assertEqual(seen, ["baseline", "candidate", "candidate", "baseline"])
        self.assertEqual([r["pair"] for r in result["runs"]], [1, 1, 2, 2])
        stats = result["summary"]["pagePrepared"]
        self.assertAlmostEqual(stats["pairedRatio"], (2.0 + 0.1) / 2)
        self.assertEqual(stats["usage"]["candidate"], {"steps": 1, "bytes": 2})
        self.assertEqual(stats["usage"]["baseline"]["steps"], MAX)

    def test_repeated_case_needs_identical_budget_observations(self):
        sample = fixture("reads")
        valid = json.dumps(sample).encode()
        sample["cases"][1]["usage"]["bytes"] += 1
        replies = [valid] * 3 + [json.dumps(sample).encode()]
        with patch("compare_queries.subprocess.check_output", side_effect=replies):
            with self.assertRaisesRegex(Failure, "budget"):
                compare_mode(".", {s: s for s in SIDES}, "reads", 2)

    def test_ambiguous_result_never_counts_as_a_success(self):
        data = json.dumps(fixture("execute")).replace('{"mode":', '{"mode":"reads","mode":')
        with patch("compare_queries.subprocess.check_output", return_value=data.encode()):
            with self.assertRaisesRegex(Failure, "duplicate"):
                compare_mode(".", {s: s for s in SIDES}, "execute", 2)
