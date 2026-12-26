"""Bind acceptance to the actual files from a trusted platform check."""
from contextlib import redirect_stderr, redirect_stdout
import copy
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import run_core


class PlatformReport(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.executor = run_core.Executor(self.root)
        self.path = self.root / "platform.json"
        for kind, file in self.executor.files.items():
            file.write_bytes(kind.encode())
        self.meta = dict(platform="Test", machine="test64", head="a" * 40, revision="a" * 7,
                         cargoLockSha256="c" * 64, binarySha256=self.executor.digests())
        programs = {}
        for key, label in [("runner", "pavo-runner"), ("server", "pavodb-server"), ("ffi", "ffi")]:
            programs[label] = dict(name=self.executor.files[key].name,
                                   sha256=self.meta["binarySha256"][key])
        ids = ("cli-paths c-abi exports http python viewer jsonl commit-crash "
               "docs platform-tests ffi-tests format lint workspace minimal build").split()
        self.doc = dict(format=1, automated="PASS", smokeOnly=False, profile="debug",
                        artifacts=programs, platform=dict(system="Test", machine="test64",
                                                         commit="a" * 40, dirty=False,
                                                         lockSha256="c" * 64),
                        checks=[dict(id=key, status="PASS") for key in ids])

    def save(self, doc):
        self.path.write_text(json.dumps(doc, indent=2), encoding="utf-8")

    def check(self, doc, meta=None):
        self.save(doc)
        return run_core.check_platform_identity(self.path, self.executor,
                                                copy.deepcopy(self.meta if meta is None else meta))

    def invoke(self, name):
        out = self.root / name
        metadata = patch.object(run_core, "metadata", return_value=copy.deepcopy(self.meta))
        command = patch.object(run_core.Executor, "run", return_value={"checked": True})
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()), metadata, command as execute:
            rc = run_core.main(["--ids", "C01", "--bin-dir", str(self.root),
                                "--platform-report", str(self.path), "--report", str(out)])
        record = json.loads(out.read_bytes())
        self.assertEqual(record["total"], 200)
        self.assertEqual(record["platformReportSha256"], hashlib.sha256(self.path.read_bytes()).hexdigest())
        self.assertNotIn(str(self.root), str(record))
        return rc, execute.call_count, record

    def test_same_files_with_full_or_smoke_report_keep_partial_selection(self):
        for smoke in [False, True]:
            self.save(dict(self.doc, smokeOnly=smoke, checks=self.doc["checks"][:8 if smoke else 16]))
            rc, calls, report = self.invoke(f"{smoke}.json")
            self.assertEqual((rc, calls, report["status"]), (2, 1, "partial"))
            self.assertIs(report["platformSmokeOnly"], smoke)
            self.assertNotIn("platformError", report)

    def test_one_changed_or_absent_file_blocks_even_an_unrelated_selected_case(self):
        for key, program in self.doc["artifacts"].items():
            with self.subTest(key=key):
                stale = copy.deepcopy(self.doc)
                stale["artifacts"][key]["sha256"] = "0" * 64
                self.save(stale)
                rc, calls, report = self.invoke(f"{key}.json")
                self.assertEqual((rc, calls, report["status"]), (1, 0, "fail"))
                self.assertEqual(report["counts"], {"blocked": 1, "not-run": 199})
                self.assertIn(key, report["platformError"])
                bad = {**self.doc["artifacts"], key: dict(program, name="wrong")}
                self.assertIn(key, self.check(dict(self.doc, artifacts=bad)))
        missing = copy.deepcopy(self.meta)
        missing["binarySha256"]["server"] = self.doc["artifacts"]["pavodb-server"]["sha256"] = None
        self.assertTrue(self.check(self.doc, missing))

    def test_unrelated_incomplete_or_malformed_report_is_refused(self):
        for change in [dict(automated="FAIL"), dict(format=True), dict(smokeOnly=1),
                       dict(profile="release"), dict(checks=[]), dict(checks=[None] * 16),
                       dict(checks=[dict(id="cli-paths", status="FAIL"), *self.doc["checks"][1:]]),
                       dict(checks=[dict(id="wrong", status="PASS"), *self.doc["checks"][1:]]),
                       dict(checks=[self.doc["checks"][0]] * 16), dict(platform=[]), dict(artifacts=None)]:
            self.assertTrue(self.check(dict(self.doc, **change)))
        for field, bad in [("dirty", True), ("dirty", 0), ("commit", "f" * 40),
                           ("lockSha256", "0" * 64), ("system", "other"), ("machine", "other")]:
            self.assertTrue(self.check(dict(self.doc, platform={**self.doc["platform"], field: bad})))
        for field in ("head", "revision", "cargoLockSha256"):
            self.assertTrue(self.check(self.doc, {**self.meta, field: None}))
        self.assertTrue(self.check(self.doc, dict(self.meta, revision="aaaaaaa-dirty")))
        duplicated = '{"automated":"FAIL",' + json.dumps(self.doc)[1:]
        invalid = '{"timestamp":NaN,' + json.dumps(self.doc)[1:]
        for raw in [b"\xff", b"{", b"null", duplicated.encode(), invalid.encode()]:
            self.path.write_bytes(raw)
            self.assertTrue(run_core.check_platform_identity(self.path, self.executor,
                                                             copy.deepcopy(self.meta)))


if __name__ == "__main__":
    unittest.main()
