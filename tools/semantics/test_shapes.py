"""Blank-node identity, cardinality and every field of the SHACL report matter."""
import unittest
from shacl_core import candidate, compare


def record(node):
    return {"focusNode": node, "value": None,
            "resultPath": {"inverse": True, "predicate": "<urn:p>"},
            "sourceConstraintComponent": "<urn:test>", "resultSeverity": "<urn:alert>"}


class Reports(unittest.TestCase):
    def test_shared_blank_node_and_multiple_results(self):
        def report(*nodes):
            return candidate({"conforms": False, "results": [record(node) for node in nodes]})
        a = report("_:x", "_:x")
        self.assertTrue(compare(a, report("_:y", "_:y")))
        self.assertFalse(compare(a, report("_:y", "_:z")))
        self.assertFalse(compare(a, report("_:x")))

    def test_comparison_does_not_ignore_extra_value_or_path_direction(self):
        def report(**kw):
            return candidate({"conforms": False, "results": [dict(record("<urn:a>"), **kw)]})
        self.assertFalse(compare(report(), report(value='"v"@fr')))
        self.assertFalse(compare(report(), report(resultPath={"inverse": False, "predicate": "<urn:p>"})))
        self.assertFalse(compare(report(), report(resultSeverity="<urn:other>")))
