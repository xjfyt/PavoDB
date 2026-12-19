"""Verify that both CLI modes use one fixture and fail on result drift."""
import unittest

from bench import Failure
from on_demand import QUERY_BYTES, compare_queries


class OnDemandTest(unittest.TestCase):
    def measure(self, bad_key=None, wrong=None):
        commands = {}

        def invoke(name, args):
            commands[name] = args
            if name == bad_key:
                return wrong
            if "[:E]" in args[-1]:
                return [{"columns": ["id"], "rows": [[12], [12]]}]
            if "count(*)" in args[-1]:
                return [{"columns": ["total"], "rows": [[12]]}]
            return [{"columns": ["id", "body"], "rows": [[12, "last"]]}]

        compare_queries(invoke, "graph.pavo", ["--max-graph-bytes", "1024"], 12, "last")
        return commands

    def test_same_query_and_parameters(self):
        commands = self.measure()
        for disk, full in (("diskCount", "fullCount"), ("diskTail", "full"), ("diskHop", "fullHop")):
            self.assertEqual(commands[disk][:3], ["--disk-query", "--query-bytes", str(QUERY_BYTES)])
            self.assertEqual(commands[full][0], "--read-only")
            self.assertEqual(commands[disk][3:], commands[full][1:])
            self.assertEqual(commands[full][1:4], ["graph.pavo", "--max-graph-bytes", "1024"])

    def test_each_mode_checks_columns_values_and_types(self):
        bad = {
            "diskHop": [{"columns": ["id"], "rows": [[12]]}],
            "fullHop": [{"columns": ["id"], "rows": [[11], [12]]}],
            "diskCount": [{"columns": ["total"], "rows": [[12.0]]}],
            "fullCount": [{"columns": ["wrong"], "rows": [[12]]}],
            "diskTail": [{"columns": ["id", "body"], "rows": [[12, "wrong"]]}],
            "full": [{"columns": ["id", "body"], "rows": [[12, "last"], [12, "last"]]}],
        }
        for key, wrong in bad.items():
            with self.subTest(key=key), self.assertRaisesRegex(Failure, key):
                self.measure(key, wrong)


if __name__ == "__main__":
    unittest.main()
