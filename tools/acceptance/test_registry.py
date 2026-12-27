"""冻结分母、来源、缺项和报告的反例。"""

from contextlib import redirect_stderr, redirect_stdout
import copy
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import registry
from registry import IDS, audit, frozen, implementations, text_hash, validate
from run_core import Executor, main, measure, summarize, verify_identity
from runner_cases import Difference, Inconclusive
from scenarios import Scenario


class Corpus(unittest.TestCase):
    def test_inventory_is_frozen(self):
        doc = frozen()
        cases = implementations()
        self.assertEqual(len(cases), 200)
        self.assertEqual(list(cases), IDS)
        self.assertEqual(audit(doc, cases), {})

    def test_missing_case_duplicate_fixture_and_wrong_denominator(self):
        doc = frozen()
        for field in ["title", "id", "sha256"]:
            wrong = copy.deepcopy(doc)
            wrong["cases"][2][field] = wrong["cases"][0][field]
            with self.subTest(field=field), self.assertRaises(Difference):
                validate(wrong)
        wrong = copy.deepcopy(doc)
        wrong["groups"]["C"][1] += 1
        with self.assertRaises(Difference):
            validate(wrong)
        doc["cases"].pop()
        with self.assertRaises(Difference):
            validate(doc)

    def test_missing_implementation_and_changed_input_are_blocked(self):
        doc = frozen()
        cases = implementations()
        del cases["M05"]
        cases["P01"] = Scenario("P01", cases["P01"].title, "runner", {"steps": []})
        self.assertEqual(set(audit(doc, cases)), {"M05", "P01"})
        cases["P31"] = cases["P02"]
        with self.assertRaises(Difference):
            audit(doc, cases)

    def test_one_modified_external_source_only_blocks_its_callers(self):
        doc = frozen()
        doc["sources"]["tools/typescript/pavodb.test.ts"] = "0" * 64
        self.assertEqual(set(audit(doc, implementations())), {"H11", "H12", "H13", "H14", "H15"})

    def test_text_hash_accepts_only_line_ending_changes(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "source"
            path.write_bytes(b"input\r\n")
            stamp = text_hash(path)
            path.write_bytes(b"input\n")
            self.assertEqual(text_hash(path), stamp)
            path.write_bytes(b"other\n")
            self.assertNotEqual(text_hash(path), stamp)


class Reports(unittest.TestCase):
    def test_absent_binary_and_frozen_denominator(self):
        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            path = Path(tmp) / "report.json"
            args = ["--bin-dir", tmp, "--report", str(path), "--ids", "C01"]
            self.assertEqual(main(args), 1)
            original = path.read_bytes()
            report = json.loads(original)
            self.assertEqual(report["counts"], {"blocked": 1, "not-run": 199})
            self.assertEqual(report["total"], 200)
            self.assertEqual(report["groups"]["C"]["total"], 30)
            self.assertIn("pavo-runner", report["cases"][0]["reason"])
            with self.assertRaises(SystemExit):
                main(args)
            self.assertEqual(path.read_bytes(), original)

    def test_missing_windows_import_library_blocks_native_checks(self):
        cases = implementations()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "pavodb_ffi.dll").touch()
            with patch("sys.platform", "win32"), patch("host_cases.shutil.which", return_value="cl.exe"), \
                    patch("host_cases.require_package"), patch("host_cases.invoke") as invoke:
                runner = Executor(root)
                for name in ("H16", "H17"):
                    result = measure(runner, cases[name])
                    self.assertEqual(result["status"], "blocked")
                    self.assertEqual(result["reason"], "missing pavodb_ffi.dll.lib")
                invoke.assert_not_called()
                (root / "pavodb_ffi.dll.lib").touch()
                for name in ("H16", "H17"):
                    output = "\n".join(cases[name].spec["lines"]).encode("utf-8")
                    invoke.return_value = subprocess.CompletedProcess([], 0, output, b"")
                    self.assertEqual(measure(runner, cases[name])["status"], "pass")

    def test_manifest_drift_blocks_execution(self):
        with tempfile.TemporaryDirectory() as tmp, redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            output = Path(tmp) / "report.json"
            with patch.object(registry, "PIN", "0" * 64), patch.object(Executor, "run") as execute:
                self.assertEqual(main(["--report", str(output)]), 1)
                self.assertFalse(execute.called)
            report = json.loads(output.read_bytes())
            self.assertIn("digest mismatch", report["manifestError"])
            self.assertEqual(report["counts"], {"blocked": 200})

    def test_partial_duplicate_or_interrupted_reports_never_pass(self):
        records = [{"id": key, "status": "pass"} for key in IDS]
        self.assertEqual(summarize({"cases": records}), 0)
        self.assertEqual(summarize({"cases": records, "interrupted": True}), 1)
        self.assertEqual(summarize({"cases": records[:-1]}), 1)
        self.assertEqual(summarize({"cases": records[:-1] + records[:1]}), 1)
        records[0]["status"] = "not-run"
        self.assertEqual(summarize({"cases": records}), 2)
        records[1]["status"] = "difference"
        self.assertEqual(summarize({"cases": records}), 1)

    def test_changed_binary_invalidates_only_bound_observations(self):
        records = [{"status": "pass", "kind": k} for k in ("runner", "native", "typescript", "driver")]
        baseline = {"runner": "a", "server": "b", "ffi": "c"}
        result = {"cases": records, "binarySha256": baseline}
        verify_identity(result, {**baseline, "runner": "changed"})
        self.assertEqual([row["status"] for row in records],
                         ["inconclusive", "pass", "inconclusive", "pass"])

    def test_failures_timeouts_and_empty_evidence_are_explicit(self):
        with patch.object(Executor, "run") as call:
            executor = Executor(Path("."))
            call.return_value = None
            self.assertEqual(measure(executor, None)["status"], "inconclusive")
            for error, expected in [(TimeoutError(), "timeout"), (FileNotFoundError(), "blocked"),
                                    (Difference(), "difference"), (Inconclusive(), "inconclusive"),
                                    (subprocess.CalledProcessError(1, "private"), "error")]:
                call.side_effect = error
                result = measure(executor, None)
                self.assertEqual(result["status"], expected)
                self.assertNotIn("private", result["reason"])


if __name__ == "__main__":
    unittest.main()
