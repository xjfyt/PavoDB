import copy
import unittest

from bench import Failure
from point_batch import validate


class BatchResult(unittest.TestCase):
    def test_reject_partial_work_and_mismatched_control(self):
        fixture = {"nodes": 10000, "edges": 100000}
        good = dict(fixture, rejectedTailAt=4096, reopenedRows=4096,
                    openAndAuditMs=1.5, reopenAndAuditMs=1.1,
                    rounds=[dict(rows=1024, width=w, commits=1024//w, encodedBytes=80000,
                                 writeNs=120000) for w in (1, 64, 64, 1)])
        validate(good, fixture)
        for k, v in (("reopenedRows", 4095), ("rejectedTailAt", 4095), ("edges", 10),
                     ("rounds", good["rounds"][:3]), ("openAndAuditMs", float("inf"))):
            with self.subTest(field=k), self.assertRaises(Failure):
                validate({**good, k: v}, fixture)
        for k, v in (("rows", 1023), ("width", 1), ("commits", 15), ("encodedBytes", 90000),
                     ("writeNs", True)):
            bad = copy.deepcopy(good)
            bad["rounds"][2][k] = v
            with self.subTest(field=k), self.assertRaises(Failure):
                validate(bad, fixture)
