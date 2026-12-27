"""The semantic suite cannot pass by selecting a smaller or changed corpus."""
import hashlib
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

    def run_with_change(self, target, remove=False, fail=False):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            out = root / "report.json"
            targets = {c["target"]: root / c["target"] for c in self.cases}
            targets["unused"] = root / "unused"
            for path in targets.values():
                path.write_bytes(b"original\r\n")

            def execute(binary, case):
                self.assertEqual(binary, targets[case["target"]].resolve())
                if fail and case["id"] == "S01":
                    raise suite.Difference("test assertion failed")
                if case["id"] == self.cases[-1]["id"]:
                    if remove:
                        targets[target].unlink()
                    else:
                        # Binary hashes must not normalize CRLF as source hashes do.
                        targets[target].write_bytes(b"original\n")

            argv = patch.object(suite.sys, "argv", ["run_knowledge", "--report", str(out)])
            host = patch.object(suite.platform, "platform", return_value="test")
            git = patch.object(subprocess, "check_output", return_value="a" * 40)
            build = patch.object(suite, "build", return_value=targets)
            run_case = patch.object(suite, "run_case", side_effect=execute)
            with argv, host, git, build, run_case, patch("builtins.print"):
                code = suite.main()
            return code, json.loads(out.read_bytes())

    def test_changed_or_missing_binary_invalidates_only_its_passes(self):
        for remove in (False, True):
            with self.subTest(remove=remove):
                code, report = self.run_with_change("model", remove=remove)
                self.assertEqual((code, report["status"], report["passed"]), (2, "INCOMPLETE", 36))
                original = hashlib.sha256(b"original\r\n").hexdigest()
                self.assertEqual(report["binaries"]["model"], original)
                for row in report["cases"]:
                    if row["target"] == "model":
                        self.assertEqual(row["status"], "INCOMPLETE")
                        self.assertIn("unavailable" if remove else "changed", row["reason"])
                    else:
                        self.assertEqual(row["status"], "PASS")

    def test_binary_change_preserves_assertion_failure(self):
        code, report = self.run_with_change("model", fail=True)
        self.assertEqual((code, report["status"], report["incomplete"]), (1, "FAIL", 1))
        first, second = report["cases"][:2]
        self.assertEqual((first["status"], first["reason"]), ("FAIL", "test assertion failed"))
        self.assertEqual(second["status"], "INCOMPLETE")

    def test_unused_binary_does_not_affect_results(self):
        code, report = self.run_with_change("unused", remove=True)
        self.assertEqual((code, report["status"], report["passed"]), (0, "PASS", 38))
        self.assertEqual(set(report["binaries"]), {c["target"] for c in self.cases})


if __name__ == "__main__":
    unittest.main()
