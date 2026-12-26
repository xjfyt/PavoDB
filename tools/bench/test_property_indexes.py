"""Guard the benchmark's correctness checks and the child measurement contract."""
import sys
from pathlib import Path
import tempfile
import unittest

from bench import Failure
from property_indexes import check_state, exact
from workload_process import execute


class Measurements(unittest.TestCase):
    def test_worker_status_and_output(self):
        with tempfile.TemporaryDirectory() as temp:
            metrics, output, diagnostic = execute(
                [sys.executable, "-I", "-S", "-c", "print(input()); raise SystemExit(7)"],
                temp, script="received")
            self.assertEqual((metrics["exit"], output.strip(), diagnostic), (7, b"received", ""))
            if sys.platform in ("linux", "win32"):
                self.assertGreater(metrics["peakRssBytes"], 0)
                for field in ("readBytes", "writeBytes"):
                    self.assertGreaterEqual(metrics[field], 0)

    def test_typed_oracle_rejects_numeric_substitutions(self):
        for bad in (True, 1.0, "1"):
            with self.assertRaises(Failure):
                exact([[bad]], [[1]], "value")

    def test_verify_requires_both_new_and_old_keys_and_correct_plan(self):
        def check(bad):
            with tempfile.TemporaryDirectory() as temp:
                path = Path(temp) / "probe"
                path.write_bytes(b"x")

                def invoke(name, *_args):
                    if name.endswith("Info"):
                        return [{"hasIndexes": True, "logicalBytes": 12, "nodes": 1, "edges": 0,
                                 "propertyIndexes": [{"table": "V", "field": "score",
                                                      "nonNull": 1, "distinct": 1}]}]
                    if name.endswith("Plan"):
                        return [{"rows": [["NodeScan" if bad == "plan" else "PropertySeek"]]}]
                    if bad == "mutation":
                        path.write_bytes(b"y")
                    rows = [[1, 22]] if name.endswith("Present") or bad == "stale" else []
                    return [{"columns": ["id", "score"], "rows": rows}]

                return check_state(invoke, path, "probe", 1, 12, 22, True)

        self.assertEqual(check(None)["nodes"], 1)
        for broken in ("plan", "stale", "mutation"):
            with self.subTest(broken=broken), self.assertRaises(Failure):
                check(broken)


if __name__ == "__main__":
    unittest.main()
