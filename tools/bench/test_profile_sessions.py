import unittest

from bench import Failure
from profile_sessions import audit_of, check_profile, expected, schedule, summarize
from workload_report import signature


class ProfileWorkloads(unittest.TestCase):
    def test_comparison_order_and_nearest_rank(self):
        self.assertEqual(list(schedule(2)), ["plain", "counts", "counts", "plain", "timing"])
        self.assertEqual(summarize([4, 2, 1, 3]), {"n": 4, "p50": 2, "p95": 4, "max": 4})
        self.assertEqual(summarize(list(range(101)))["p95"], 95)
        with self.assertRaises(Failure):
            summarize([])

    def test_audit_cannot_exceed_open_or_switch_to_an_unchecked_path(self):
        spec = signature("large", "long-tail")
        a = dict(nodes=spec["nodes"], edges=spec["edges"], propertyKeys=0,
                 endpointHits=19999999, endpointChecks=19999999,
                 denseEdges=0, packedEdges=spec["edges"], wideEdges=0, directEdges=0,
                 nodePassNs=1, edgePassNs=2, finishNs=3, auditNs=6)

        def check(**changes):
            audit_of(dict(openNs=7, audit=dict(a, **changes)), spec, "counts")

        check()
        for fields in [dict(packedEdges=0), dict(auditNs=8), dict(finishNs=4),
                       dict(nodePassNs=True), dict(endpointHits=1)]:
            with self.subTest(fields=fields), self.assertRaises(Failure):
                check(**fields)

    def test_cancellation_cannot_turn_into_partial_success(self):
        rows, stage = expected(signature("medium", "uniform"))["cancel"]
        self.assertEqual(len(rows), 50)
        self.assertEqual(rows[0], rows[1])

        def op(name, estimate, calls, reads, nodes, edges):
            return dict(operator=name, estimatedReads=estimate, calls=calls, actualReads=reads,
                        nodeRecords=nodes, edgeRecords=edges)

        ops = [op("PrimaryKeySeek", 1, 1, 1, 1, 0), op("AdjacencySeek", None, 1, 50, 51, 50),
               op("AdjacencySeek", None, 50, 50, 100, 50),
               op("Project", None, None, None, None, None)]
        t = dict(elapsedNs=4, consumerNs=1, firstRowNs=1, lastRowNs=3)
        p = dict(complete=False, matchedRows=50, rows=50, batches=2, steps=500, bytes=8000,
                 operators=ops, timing=t)

        def check(**fields):
            return check_profile("cancel", dict(p, **fields), "timing", rows, stage)

        self.assertNotIn("timing", check())
        for fields in [dict(complete=True), dict(rows=100), dict(steps=True), dict(batches=1),
                       dict(operators=ops[1:]), dict(timing=dict(t, lastRowNs=5))]:
            with self.subTest(fields=fields), self.assertRaises(Failure):
                check(**fields)
