"""禁止将空选、跳过的宿主或不完整的官方驱动验证计为成功。"""

import json
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

from host_cases import CASES, check_driver, check_smoke, verify_tap
from runner_cases import Difference


class HostHarness(unittest.TestCase):
    def test_tap_exact_pass(self):
        name = "the selected test"
        output = ("ok 1 - the selected test\n1..1\n# tests 1\n# pass 1\n# fail 0\n"
                  "# cancelled 0\n# skipped 0\n# todo 0\n")
        verify_tap(output, name)
        for bad in [output.replace("test\n", "test # SKIP\n"), output.replace("pass 1", "pass 0"),
                    output.replace("the selected", "a different"), output.replace("skipped 0", "skipped 1")]:
            with self.subTest(bad=bad), self.assertRaises(Difference):
                verify_tap(bad, name)

    def test_zero_exit_without_success_line(self):
        spec = next(case.spec for case in CASES if case.id == "H23")
        with patch("host_cases.invoke", return_value=subprocess.CompletedProcess([], 0, b"", b"")):
            with self.assertRaises(Difference):
                check_smoke("unused", spec)

    def test_driver_requires_all_named_assertions(self):
        spec = next(case.spec for case in CASES if case.id == "H25")
        cases = dict.fromkeys(spec["cases"], "pass")
        data = {"driver": spec["version"], "analytics": True, "cases": cases, "passed": True}

        def simulate(args, **_kwargs):
            Path(args[-1]).write_text(json.dumps(data), encoding="utf-8")
            return subprocess.CompletedProcess(args, 0, b"", b"")

        with patch("host_cases.require_package"), patch("host_cases.invoke", side_effect=simulate):
            check_driver("unused", spec)
            cases["revocation"] = "not-run"
            with self.assertRaises(Difference):
                check_driver("unused", spec)
            del cases["revocation"]
            with self.assertRaises(Difference):
                check_driver("unused", spec)


if __name__ == "__main__":
    unittest.main()
