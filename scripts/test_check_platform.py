"""Self-contained contract tests for the platform checker, no host build."""
from argparse import Namespace
from contextlib import redirect_stdout
import importlib.util
import io
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

SPEC = importlib.util.spec_from_file_location(
    "check_platform", Path(__file__).with_name("check-platform.py"))
checker = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(checker)


class PlatformChecks(unittest.TestCase):
    def test_failed_target_before_trailing_successes(self):
        data = (b"running 2 tests\n"
                b"test module::early ... FAILED\r\n"
                b"test module::later ... ok\n"
                b"test /unrelated/path ... FAILED\n" + b"test result: ok\n" * 2000)
        capture = io.BytesIO(data)
        capture.seek(-8192, io.SEEK_END)
        self.assertEqual(checker.failed_rust_tests(capture), "\nFailed Rust tests: module::early")
        self.assertEqual(checker.failed_rust_tests(io.BytesIO(b"test ok ... ok\n")), "")
        failures = io.BytesIO(b"test item ... FAILED\n" * 2000)
        self.assertEqual(checker.failed_rust_tests(failures).count("item"), 4)

    def test_native_names(self):
        root = Path("target") / "debug"
        for host, exe, ffi in [
            ("Windows", "pavo.exe", "pavodb_ffi.dll"),
            ("Darwin", "pavo", "libpavodb_ffi.dylib"),
            ("Linux", "pavo", "libpavodb_ffi.so"),
        ]:
            with self.subTest(host=host):
                files = checker.binaries(root, host)
                self.assertEqual(files["ffi"], root / ffi)
                self.assertEqual(files["pavo"], root / exe)
                self.assertEqual(files["pavo-runner"].suffix, Path(exe).suffix)
                self.assertEqual(files["pavodb-server"].suffix, Path(exe).suffix)

    def test_incomplete_never_green(self):
        for states, expected in [
            ([], "INCOMPLETE"), (["PASS"], "PASS"), (["BLOCKED", "PASS"], "INCOMPLETE"),
            (["BLOCKED", "FAIL"], "FAIL"), (["UNKNOWN"], "INCOMPLETE"),
        ]:
            self.assertEqual(checker.outcome([{"status": s} for s in states]), expected)

    def test_probe_requires_evidence(self):
        with self.assertRaises(checker.Blocked):
            checker.probe_summary("commit-crash", '{"status":"inconclusive"}')
        with self.assertRaises(ValueError):
            checker.probe_summary("jsonl", '{"failed":0,"cases":{}}')
        with self.assertRaises(ValueError):
            checker.probe_summary("jsonl", '{"failed":1,"cases":{"crash":{}}}')

    def test_diagnostics(self):
        line = checker.clean("https://user:key@host/a /home/u/a Bearer secret123 token=secret456",
                             [("/home/u", "$HOME")])
        self.assertNotIn("secret", line)
        self.assertNotIn("user:key", line)
        self.assertIn("$HOME/a", line)
        with mock.patch.dict(os.environ, {"PYTHONOPTIMIZE": "2"}):
            self.assertNotIn("PYTHONOPTIMIZE", checker.environment())

    def simulate(self, smoke_only, stale, tools=None, *, missing_cli=False):
        with tempfile.TemporaryDirectory() as name, redirect_stdout(io.StringIO()):
            root = Path(name).resolve()
            files = checker.binaries(root / "debug", checker.SYSTEM)
            if stale:
                (root / "debug").mkdir()
                for key, item in files.items():
                    if not (missing_cli and key == "pavo"):
                        item.write_bytes(b"stale")
            opts = Namespace(smoke_only=smoke_only, release=False, offline=True)
            with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": name}), \
                    mock.patch.object(checker, "machine", return_value={}), \
                    mock.patch.object(checker, "require_tools", side_effect=tools), \
                    mock.patch.object(checker, "execute", return_value=(1, "failed")) as execute:
                report = checker.run(opts, root)
                for cmd in execute.call_args_list:
                    allowed = ["cargo", checker.PYTHON]
                    if smoke_only and stale:
                        allowed.append(str(files["pavo"]))
                    self.assertIn(cmd.args[0][0], allowed)
                    self.assertEqual(cmd.args[1]["CARGO_NET_OFFLINE"], "true")
                    self.assertEqual(cmd.args[1]["PAVO_CLI"], str(files["pavo"]))
                    self.assertEqual(cmd.args[1]["PAVO_RUNNER"], str(files["pavo-runner"]))
                return report

    def test_failed_build_rejects_stale_files(self):
        result = self.simulate(smoke_only=False, stale=True)
        self.assertEqual(result["automated"], "FAIL")
        self.assertEqual(result["artifacts"], {})
        self.assertTrue(all(row["status"] == "BLOCKED" for row in result["checks"]
                            if row["id"] in {"cli-paths", "c-abi", "http", "jsonl"}))

    def test_smoke_distinguishes_missing_compiler_from_client_failure(self):
        def missing(tools):
            if "rustc" in tools:
                raise checker.Blocked("missing rustc")
        result = self.simulate(smoke_only=True, stale=True, tools=missing)
        python = next(r for r in result["checks"] if r["id"] == "python")
        self.assertEqual(python["status"], "BLOCKED")
        self.assertIn("rustc", python["reason"])
        self.assertFalse(python["commands"])

    def test_python_smoke_does_not_fall_back_to_an_unrelated_cli(self):
        report = self.simulate(smoke_only=True, stale=True, missing_cli=True)
        self.assertIn("pavo-runner", report["artifacts"])
        self.assertNotIn("pavo", report["artifacts"])
        row = next(row for row in report["checks"] if row["id"] == "python")
        self.assertEqual(row["status"], "BLOCKED")
        self.assertFalse(row["commands"])

    def test_missing_artifacts_skip_smoke(self):
        result = self.simulate(smoke_only=True, stale=False)
        self.assertEqual(result["automated"], "INCOMPLETE")
        self.assertTrue(all(not row["commands"] for row in result["checks"]))
        self.assertTrue(all(s == "NOT_RUN" for s in result["manual"].values()))


if __name__ == "__main__":
    unittest.main()
