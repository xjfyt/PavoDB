import unittest
from decimal import Decimal

from reference import native_integer

from cases import CORE, REGISTRY, SCENARIOS, sql
from run import compare, equal_rows


class Evidence(unittest.TestCase):
    def test_native_integer(self):
        for n in (0, 2**63 + 3, -(2**127), 2**127 - 1):
            self.assertEqual(native_integer(Decimal(n)), n)
        for x in ("0.1", "3.0", "NaN", "Infinity", str(2**127)):
            with self.assertRaises(TypeError):
                native_integer(Decimal(x))

    def test_registry(self):
        self.assertEqual(set(REGISTRY), {f"C{i:02}" for i in range(1, 41)})
        self.assertEqual(len(CORE), 10)
        self.assertEqual(CORE - SCENARIOS.keys(), {"C30", "C32"})
        self.assertEqual(len(SCENARIOS), 25)

    def test_typed_multiset(self):
        self.assertTrue(equal_rows([[1], [2]], [[2], [1]], False))
        self.assertFalse(equal_rows([[1], [2]], [[2], [1]], True))
        self.assertFalse(equal_rows([[1], [2]], [[1], [2], [2]], False))
        for value in (True, 1.0, "1", None):
            self.assertFalse(equal_rows([[1]], [[value]], False))

    def test_missing_reply_and_wrong_stage(self):
        steps = [sql("CREATE (:V {id: 1})", errors=("constraint",))]
        error = dict(id=1, ok=False, stage="constraint", error="duplicate key")
        self.assertEqual(compare(steps, [error])[0], "pass")
        self.assertEqual(compare(steps, [dict(error, stage="parse")])[0], "difference")
        self.assertEqual(compare(steps, [dict(error, stage="unsupported")])[0], "unsupported")
        self.assertEqual(compare(steps, [dict(error, id=True)])[0], "difference")
        self.assertEqual(compare(steps, [])[0], "difference")

    def test_projection_and_partial_reply(self):
        steps = [sql("RETURN 1 AS x, 2 AS y", ["x", "y"], [[1, 2]])]
        row = dict(id=1, ok=True, columns=["x", "y"], rows=[[1, 2]], more=False)
        self.assertEqual(compare(steps, [row])[0], "pass")
        for change in (dict(columns=["y", "x"]), dict(more=True), dict(rows=[[1]])):
            self.assertEqual(compare(steps, [dict(row, **change)])[0], "difference")


if __name__ == "__main__":
    unittest.main()
