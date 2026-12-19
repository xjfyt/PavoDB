"""The semantic suite cannot pass by selecting a smaller or changed corpus."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import run_knowledge as suite


class FrozenKnowledge(unittest.TestCase):
    def setUp(self):
        self.manifest = json.loads(suite.MANIFEST.read_text(encoding="utf-8"))
        self.cases = self.manifest["cases"]

    def test_frozen_sources(self):
        self.assertEqual(suite.frozen(), self.cases)
        self.assertEqual(len(self.cases), 38)

    def test_changed_manifest_or_source(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "manifest"
            path.write_bytes(suite.MANIFEST.read_bytes() + b" ")
            with patch.object(suite, "MANIFEST", path), self.assertRaises(suite.Difference):
                suite.frozen()
        first = next(iter(self.manifest["sources"]))
        self.manifest["sources"][first] = "0" * 64
        with self.assertRaises(suite.Difference):
            suite.validate(self.manifest)
        del self.manifest["sources"][first]
        with self.assertRaises(suite.Difference):
            suite.validate(self.manifest)

    def test_duplicates_group_and_names(self):
        for changes in ({"id": self.cases[1]["id"]}, {"group": "extra"},
                        {"target": self.cases[1]["target"], "test": self.cases[1]["test"]},
                        {"test": ""}, {"target": "../other"}):
            with self.subTest(**changes), patch.dict(self.cases[0], changes):
                with self.assertRaises(suite.Difference):
                    suite.validate(self.manifest)

    def test_empty_ignored_or_other_test_is_not_a_pass(self):
        case = self.cases[0]
        output = (f"running 1 test\ntest {case['test']} ... ok\n"
                  "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured\n")
        with patch.object(subprocess, "run") as mock:
            mock.return_value = subprocess.CompletedProcess([], 0, output.encode(), b"")
            suite.run_case("runner", case)
            args = mock.call_args[0][0]
            self.assertEqual(args[1:3], [case["test"], "--exact"])
            for bad in ("running 0 tests\n", output.replace("0 ignored", "1 ignored"),
                        output.replace(case["test"], "other"), output + output):
                mock.return_value = subprocess.CompletedProcess([], 0, bad.encode(), b"")
                with self.assertRaises(suite.Difference):
                    suite.run_case("runner", case)

    def test_no_partial_success(self):
        rows = [dict(id=case["id"], status="PASS") for case in self.cases]
        self.assertEqual(suite.summary(rows)["status"], "PASS")
        self.assertEqual(suite.summary(rows[:-1])["status"], "INCOMPLETE")
        self.assertEqual(suite.summary([])["incomplete"], 38)
        rows[0]["status"] = "INCOMPLETE"
        rows[1]["status"] = "FAIL"
        self.assertEqual(suite.summary(rows), dict(planned=38, passed=36, failed=1,
                                                  incomplete=1, status="FAIL"))
        for change in (dict(id="S99"), dict(id="S02"), dict(status="SKIP")):
            with patch.dict(rows[0], change), self.assertRaises(suite.Difference):
                suite.summary(rows)


if __name__ == "__main__":
    unittest.main()
