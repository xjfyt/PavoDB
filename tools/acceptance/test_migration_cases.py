"""复验原版拒绝、部分结果及 Python 测试跳过。"""

import json
import unittest
from unittest.mock import patch

from migration_cases import CASES, RoundTrips, verify_roundtrip
from python_cases import Blocked, verify_unittest
from runner_cases import Difference


class MigrationHarness(unittest.TestCase):
    def setUp(self):
        self.good = {f"C{i}": True for i in range(31, 36)}

    def test_both_origins_required_even_when_one_appears_first(self):
        with patch("migration_cases.roundtrip", side_effect=[self.good, Blocked("missing")]) as call:
            runs = RoundTrips("runner")
            for case in CASES[:5]:
                with self.assertRaises(Blocked):
                    runs.check(case.spec)
            self.assertEqual(call.call_count, 2)

    def test_earlier_observations_do_not_erase_later_failure(self):
        partial = verify_roundtrip(json.dumps({**self.good, "C35": False}), 1)
        with patch("migration_cases.roundtrip", side_effect=[partial, self.good]):
            runs = RoundTrips("runner")
            self.assertEqual(runs.check(CASES[0].spec)["point"], "C31")
            with self.assertRaises(Difference):
                runs.check(CASES[4].spec)

    def test_missing_non_boolean_or_inconsistent_status(self):
        for bad in [{"C31": True}, {**self.good, "C31": 1}, {**self.good, "C32": False}]:
            with self.subTest(bad=bad), self.assertRaises(Difference):
                verify_roundtrip(json.dumps(bad), 0)

    def test_unittest_skips_or_different_names_never_count(self):
        result = "test_read (suite.Check.test_read) ... ok\nRan 1 test in 0.1s\nOK"
        verify_unittest(result, "suite.Check.test_read")
        for bad in [result.replace("... ok", "... skipped"), result + " (skipped=1)",
                    result.replace("1 test", "0 tests"), result.replace("test_read", "test_other")]:
            with self.subTest(bad=bad), self.assertRaises(Difference):
                verify_unittest(bad, "suite.Check.test_read")


if __name__ == "__main__":
    unittest.main()
