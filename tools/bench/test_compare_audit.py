"""Synthetic sparse-audit records, independent of the Rust workers."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import compare_audit as a
from bench import Failure


def records(shape="wide-spaced", base=262144, *, packed=0, wide=None, direct=0, hits=None):
    n = base + 5
    prepare = dict(format=1, shape=shape, base=base, mode="prepare", nodes=n, edges=n,
                   logicalBytes=110 * n, usage=[4 * n, 200 * n])
    paths = dict(endpointChecks=2 * n, endpointHits=2 * n if hits is None else hits,
                 packed=packed, wide=n if wide is None else wide, direct=direct, dense=0)
    sample = dict(prepare, mode="sample", usage=prepare["usage"].copy(), paths=paths,
                  ns=dict(open=2, audit=20, nodePass=3, edgePass=10, finish=0))
    return prepare, sample


class SparseAuditRecords(unittest.TestCase):
    def test_exact_paths_at_each_width_and_split(self):
        for shape, base, expected in [
            ("wide-spaced", 128, dict(direct=133, wide=0)),
            ("wide", 128, dict(direct=133, wide=0, hits=63)),
            ("singleton", 262144, dict(packed=262149, wide=0)),
            ("permuted", 128, dict(direct=133, wide=0)),
            ("permuted", 262144, dict(packed=262149, wide=0)),
            ("rare", 524288, dict(packed=524293, wide=0)),
            ("spaced", 262144, dict(packed=262149, wide=0)),
            ("offset", 262144, dict(packed=65536, wide=196613)),
            ("wide", 524288, dict(packed=131072, wide=393221, hits=262143)),
            ("wide-singleton", 262144, dict(wide=262149)),
            ("wide-spaced", 524288, dict(wide=524293)),
        ]:
            with self.subTest(shape=shape, base=base):
                prepare, sample = records(shape, base, **expected)
                a.validate(prepare, shape, base, "prepare")
                a.validate(sample, shape, base, "sample", prepare)

    def test_preparation_requires_exact_counts_and_positive_costs(self):
        for key, value in [("format", True), ("mode", "sample"), ("shape", "singleton"),
                           ("base", 128), ("nodes", 262144), ("edges", 262148),
                           ("logicalBytes", 0), ("usage", [1048595, 10]),
                           ("usage", [1048596, 0]), ("usage", [1048596, True])]:
            prepare, _ = records()
            prepare[key] = value
            with self.subTest(key=key, value=value), self.assertRaises(Failure):
                a.validate(prepare, "wide-spaced", 262144, "prepare")

    def test_rejects_drift_even_if_paths_still_add_up(self):
        prepare, sample = records()
        paths = sample["paths"]
        steps, size = sample["usage"]
        for changes in [
            dict(mode="prepare"), dict(logicalBytes=sample["logicalBytes"] + 1),
            dict(usage=[steps, size + 1]),
            dict(paths=dict(paths, wide=262148, packed=1)),
            dict(paths=dict(paths, wide=262148, direct=1)),
            dict(paths=dict(paths, wide=262148, dense=1)),
            dict(paths=dict(paths, endpointChecks=524299)),
            dict(paths=dict(paths, endpointHits=524297)),
        ]:
            with self.subTest(changes=changes), self.assertRaises(Failure):
                a.validate(dict(sample, **changes), "wide-spaced", 262144, "sample", prepare)

    def test_timings_must_fit_the_audit_but_open_is_separate(self):
        prepare, sample = records()
        sample["ns"].update(open=100, finish=7)
        a.validate(sample, "wide-spaced", 262144, "sample", prepare)
        for changes in [dict(open=0), dict(audit=0), dict(nodePass=0),
                        dict(edgePass=0, finish=0), dict(finish=-1),
                        dict(edgePass=True), dict(finish=8)]:
            bad = dict(sample, ns=dict(sample["ns"], **changes))
            with self.subTest(changes=changes), self.assertRaises(Failure):
                a.validate(bad, "wide-spaced", 262144, "sample", prepare)


def runs(candidate_first=False):
    # Each tuple is (audit, edge pass, finish). Vary the tail independently.
    baseline = [(20, 3, 7), (41, 17, 3), (80, 5, 35), (81, 39, 1)]
    candidate = [(10, 4, 0), (60, 8, 2), (80, 37, 3), (18, 7, 1)]
    rows = []
    for i, (left, right) in enumerate(zip(baseline, candidate)):
        pair = [("baseline", left), ("candidate", right)]
        if bool(i % 2) != candidate_first:
            pair.reverse()
        for side, (audit, edge, finish) in pair:
            _, sample = records()
            sample["ns"].update(audit=audit, edgePass=edge, finish=finish)
            rows.append(dict(pair=i + 1, side=side, payload=sample))
    return rows


class SparseAuditPairs(unittest.TestCase):
    def test_sum_before_aggregation_and_take_median_of_paired_ratios(self):
        for first in (False, True):
            results = a.summarize(runs(first), 4, first)
            for name, before, after, ratio, faster in [
                ("audit", 60.5, 39, 0.75, 2),
                ("edgeAndFinish", 30, 9, 0.45, 3),
            ]:
                with self.subTest(candidate_first=first, metric=name):
                    stat = results[name]
                    self.assertEqual(stat["baselineMedianNs"], before)
                    self.assertEqual(stat["candidateMedianNs"], after)
                    self.assertAlmostEqual(stat["pairedRatio"], ratio)
                    self.assertEqual(stat["fasterPairs"], faster)

    def test_incomplete_pairs_and_wrong_order(self):
        rows = runs()
        for data, pairs in [
            (rows[:-1], 4), (rows[:-2], 3), (runs(True), 4), (rows, 2),
            (rows[:2] + rows[2:4][::-1] + rows[4:], 4),
            ([dict(rows[0], pair=2)] + rows[1:], 4),
            (rows[:-1] + [rows[-2]], 4),
        ]:
            with self.subTest(pairs=pairs, n=len(data)), self.assertRaises(Failure):
                a.summarize(data, pairs, False)


class SparseAuditProcesses(unittest.TestCase):
    def invoke(self, mutate=None, shape="singleton"):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        output = root / "out.json"
        args = ["--base", "128", "--shape", shape, "--pairs", "2",
                "--candidate-first", "--report", str(output)]
        for side in ("baseline", "candidate"):
            (root / side).write_text(side, encoding="utf-8")
            args.extend(["--" + side, str(root / side), "--" + side + "-revision", "c" * 40])
        prepare, sample = records(shape, 128, wide=0, direct=133)

        def worker(item, command, cwd):
            exe, mode, actual, base, db = command
            self.assertEqual((actual, base), (shape, 128))
            if mode == "prepare":
                self.assertFalse(db.exists())
                db.write_bytes(b"graph")
                item["payload"] = prepare
            else:
                self.assertEqual(db.read_bytes(), b"graph")
                if mutate:
                    (db if mutate == "fixture" else exe).write_bytes(b"other")
                item["payload"] = sample
            return item["payload"]

        with patch.object(a, "measured", worker), redirect_stdout(io.StringIO()):
            code = a.main(args)
        self.assertEqual(code, int(mutate is not None))
        return args, output

    def test_permuted_is_distinct_even_with_identical_adjacency_paths(self):
        _, output = self.invoke(shape="permuted")
        result = json.loads(output.read_bytes())
        self.assertEqual(result["shape"], "permuted")
        for base in a.BASES:
            self.assertEqual(a.paths("permuted", base), a.paths("singleton", base))
        sample = dict(result["runs"][0]["payload"], shape="singleton")
        with self.assertRaises(Failure):
            a.validate(sample, "permuted", 128, "sample", result["prepare"]["payload"])

    def test_keeps_input_identity_and_never_replaces_a_report(self):
        args, output = self.invoke()
        before = output.read_bytes()
        result = json.loads(before)
        self.assertEqual(result["status"], "PASS")
        self.assertEqual([r["side"] for r in result["runs"]],
                         ["candidate", "baseline", "baseline", "candidate"])
        self.assertEqual(result["summary"]["audit"]["fasterPairs"], 0)
        with redirect_stderr(io.StringIO()), patch.object(a, "measured") as worker:
            self.assertEqual(a.main(args), 1)
            worker.assert_not_called()
        self.assertEqual(before, output.read_bytes())

    def test_file_or_worker_changes_prevent_a_timing_summary(self):
        for change in ("fixture", "worker"):
            with self.subTest(change=change):
                _, output = self.invoke(change)
                result = json.loads(output.read_bytes())
                self.assertEqual(result["status"], "FAIL")
                self.assertIn(change, result["error"])
                self.assertNotIn("summary", result)
                self.assertEqual(len(result["runs"]), 1)
