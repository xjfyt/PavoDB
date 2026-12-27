"""Self-contained contract tests for the platform checker, no host build."""
from argparse import Namespace
from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import io
import json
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


class PreservedBinaries(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.target = self.root / "build"
        self.output = self.root / "候选"
        for patch in (mock.patch.dict(os.environ, CARGO_TARGET_DIR=str(self.target), CARGO_BUILD_TARGET=""),
                      mock.patch.object(checker, "ROOT", self.root)):
            patch.start()
            self.addCleanup(patch.stop)

    def build(self, system="Windows", profile="release"):
        self.source = self.target / profile
        self.source.mkdir(parents=True)
        files = checker.binaries(self.source, system)
        extras = (["pavo-knowledge.exe", "pavodb_ffi.dll.lib"] if system == "Windows"
                  else ["pavo-knowledge"])
        for path in [*files.values(), *(self.source / name for name in extras)]:
            path.write_bytes(path.name.encode())
        self.report = dict(format=1, profile=profile, smokeOnly=False, automated="PASS",
                           checks=[{"id": name, "status": "PASS"} for name in sorted(checker.FULL_CHECKS)],
                           artifacts={k: dict(name=p.name, sha256=checker.digest(p))
                                      for k, p in files.items()})
        return extras

    def run_cli(self, *options):
        argv = ["check-platform.py", "--preserve-binaries", str(self.output), *options]
        self.err = io.StringIO()
        with mock.patch.object(checker.sys, "argv", argv), mock.patch.object(os, "chdir"), \
                mock.patch.object(checker, "run", return_value=self.report), \
                redirect_stdout(io.StringIO()), redirect_stderr(self.err):
            return checker.main()

    def test_profile_is_independent_and_companions_are_separate(self):
        for system, profile in [("Windows", "release"), ("Linux", "debug")]:
            with self.subTest(system=system), mock.patch.object(checker, "SYSTEM", system):
                self.output = self.root / system
                extras = self.build(system, profile)
                self.assertEqual(self.run_cli(*(["--release"] if profile == "release" else [])), 0)
                original, = (self.root / "artifacts/platform").glob(system + "-*.json")
                self.assertEqual((self.output / "platform.json").read_bytes(), original.read_bytes())
                self.assertEqual(json.loads(original.read_bytes()), self.report)
                self.assertEqual(json.loads((self.output / "companions.json").read_bytes()), {
                    "platformChecked": False,
                    "sha256": {name: checker.digest(self.source / name) for name in extras}})
                for src in self.source.iterdir():
                    dst = self.output / profile / src.name
                    self.assertEqual(dst.read_bytes(), src.read_bytes())
                    self.assertFalse(dst.samefile(src))

    def test_only_a_full_pass_can_publish(self):
        self.build()
        for status, code in [("FAIL", 1), ("INCOMPLETE", 2)]:
            self.report["automated"] = status
            self.assertEqual(self.run_cli(), code)
            self.assertFalse(self.output.exists())
        with self.assertRaises(SystemExit):
            self.run_cli("--smoke-only")
        self.report["automated"] = "PASS"
        self.report["checks"].pop()
        self.assertEqual(self.run_cli("--release"), 1)
        self.assertFalse(self.output.exists())

    def test_existing_or_build_directory_refused_before_checks(self):
        self.build()
        for self.output in [self.root, self.source, self.target / "other", self.source / "nested"]:
            with self.assertRaises(SystemExit):
                self.run_cli()
        self.assertFalse((self.root / "artifacts").exists())

    @mock.patch.object(checker, "SYSTEM", "Windows")
    def test_directory_claimed_during_copy_is_never_replaced(self):
        self.build()
        copy = checker.shutil.copy2

        def claim(src, saved):
            if src.name == "pavo.exe":
                self.output.mkdir()
                (self.output / "mine").write_bytes(b"keep")
            return copy(src, saved)

        with mock.patch.object(checker.shutil, "copy2", side_effect=claim):
            self.assertEqual(self.run_cli("--release"), 1)
        self.assertEqual(list(self.output.iterdir()), [self.output / "mine"])
        self.assertEqual((self.output / "mine").read_bytes(), b"keep")

    @mock.patch.object(checker, "SYSTEM", "Windows")
    def test_failed_publish_only_removes_its_own_reports(self):
        self.build()
        foreign = self.output / "unrelated"

        def fail(dst):
            foreign.write_bytes(b"keep")
            raise OSError("cannot publish")

        with mock.patch.object(Path, "rename", side_effect=fail):
            self.assertEqual(self.run_cli("--release"), 1)
        self.assertEqual(list(self.output.iterdir()), [foreign])
        self.assertEqual(foreign.read_bytes(), b"keep")

    @mock.patch.object(checker, "SYSTEM", "Windows")
    def test_changed_artifact_missing_companion_or_publish_error_leaves_no_candidate(self):
        self.build()
        with mock.patch.object(Path, "rename", side_effect=OSError("rename failed")):
            self.assertEqual(self.run_cli("--release"), 1)
            self.assertIn("rename failed", self.err.getvalue())
            self.assertFalse(self.output.exists())
        (self.source / "pavo.exe").write_bytes(b"replaced")
        self.assertEqual(self.run_cli("--release"), 1)
        self.assertIn("digest mismatch", self.err.getvalue())
        self.assertFalse(self.output.exists())
        (self.source / "pavo.exe").write_bytes(b"pavo.exe")
        (self.source / "pavodb_ffi.dll.lib").unlink()
        self.assertEqual(self.run_cli("--release"), 1)
        self.assertIn("pavodb_ffi.dll.lib", self.err.getvalue())
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
