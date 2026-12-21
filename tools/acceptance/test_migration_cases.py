"""复验原版拒绝、部分结果及 Python 测试跳过。"""

import json
from pathlib import Path
import shlex
from subprocess import CompletedProcess
import unittest
from unittest.mock import patch

from migration_cases import CASES, RoundTrips, failure_detail, verify_roundtrip
from reference_worker import fixture_open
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

    def test_roundtrip_failure_keeps_only_bounded_labels(self):
        for stderr, want in [
            (b"TimeoutExpired: command with private arguments", "TimeoutExpired"),
            (b"PermissionError: [WinError 32] private-file", "PermissionError (WinError 32)"),
            (b"OSError: [Errno 28] /private", "OSError (Errno 28)"),
            (b"RuntimeError: open/storage: /private", "RuntimeError (open/storage)"),
            (b"RuntimeError: open/storage: No mapping for the Unicode character exists "
             b"in the target multi-byte code page.", "RuntimeError (open/storage, code page mapping)"),
            (b"TimeoutError: runner timed out at close", "TimeoutError (runner timed out at close)"),
            (b"ValueError: runner closed at fetch", "ValueError (runner closed at fetch)"),
            (b"ValueError: runner closed at fetch /private", "ValueError"),
            (b"ValueError: wrong node values", "ValueError (wrong node values)"),
            (b"ValueError: wrong node values /private", "ValueError"),
            (b"private: \xff", "no classified diagnostic"),
        ]:
            with self.subTest(want=want):
                self.assertEqual(failure_detail(stderr), want)

    def test_origin_diagnostic_does_not_change_points(self):
        first = CompletedProcess([], 0, json.dumps(self.good).encode(), b"")
        partial = dict.fromkeys(self.good, False)
        partial["C32"] = True
        second = CompletedProcess([], 1, json.dumps(partial).encode(),
                                  b"TimeoutExpired: private command")
        with patch("migration_cases.require_package"), \
                patch("migration_cases.invoke", side_effect=[first, second]) as call:
            runs = RoundTrips("runner")
            self.assertEqual(runs.check(CASES[1].spec)["point"], "C32")
            for case in (CASES[0], *CASES[2:5]):
                with self.assertRaisesRegex(Difference, r"^ladybug C\d+ failed or not reached "
                                                       r"\(TimeoutExpired\)$"):
                    runs.check(case.spec)
            self.assertEqual(call.call_count, 2)

    def test_both_origins_report_open_errors_without_extra_attempts(self):
        first = CompletedProcess([], 1, json.dumps(dict.fromkeys(self.good, False)).encode(),
                                 b"RuntimeError: open/storage: /private")
        second = CompletedProcess([], 1, first.stdout, b"ValueError: runner closed at open")
        with patch("migration_cases.require_package"), \
                patch("migration_cases.invoke", side_effect=[first, second]) as call:
            runs = RoundTrips("runner")
            for case in CASES[:5]:
                with self.assertRaises(Difference) as raised:
                    runs.check(case.spec)
                reason = str(raised.exception)
                self.assertIn("kuzu " + case.spec["point"], reason)
                self.assertIn("ladybug " + case.spec["point"], reason)
                self.assertIn("open/storage", reason)
                self.assertIn("runner closed at open", reason)
                self.assertNotIn("private", reason)
            self.assertEqual(call.call_count, 2)

    def test_path_adapter_is_only_for_windows_reference_children(self):
        runner = "candidate with spaces"
        first = CompletedProcess([], 0, json.dumps(self.good).encode(), b"")
        for platform, worker in [("win32", "reference_worker.py"), ("linux", "reference.py")]:
            with self.subTest(platform=platform), patch("migration_cases.sys.platform", platform), \
                    patch("migration_cases.require_package"), \
                    patch("migration_cases.invoke", return_value=first) as call:
                RoundTrips(runner).check(CASES[0].spec)
                for args, engine in zip(call.call_args_list, ("kuzu", "ladybug"), strict=True):
                    cmd = args.args[0]
                    source = shlex.split(cmd[cmd.index("--source-runner") + 1])
                    self.assertEqual((Path(source[1]).name, source[2]), (worker, engine))
                    self.assertEqual(shlex.split(cmd[cmd.index("--runner") + 1]), [runner])

    def test_reference_adapter_preserves_open_fields_and_filename(self):
        folder = Path.cwd().anchor
        for name in ("source", "snapshot", "graph"):
            with self.subTest(name=name), patch("reference_worker.os.chdir") as change:
                root = Path(folder) / "迁移 样本"
                request = {"id": 1, "op": "open", "path": str(root / name), "readOnly": True}
                line = fixture_open(json.dumps(request) + "\n")
                change.assert_called_once_with(root)
                self.assertEqual(json.loads(line), {**request, "path": name})
        with patch("reference_worker.os.chdir") as change:
            root = Path(folder) / "ascii path"
            if root.as_posix().isascii():
                line = json.dumps({"id": 1, "op": "open", "path": str(root / "graph")}) + "\n"
                self.assertEqual(fixture_open(line), line)
            for op, path in (("open", "graph"), ("open", root / "other"), ("close", root / "graph")):
                with self.assertRaises(ValueError):
                    fixture_open(json.dumps({"id": 1, "op": op, "path": str(path)}))
            change.assert_not_called()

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
