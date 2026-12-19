"""Version import inspection is a separate gate from running the native binaries."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from check_glibc import ARTIFACTS, check, requirements, version

NEEDS = """Version definition section '.gnu.version_d' contains 1 entry:
  Name: GLIBC_9.99
Version needs section '.gnu.version_r' contains 2 entries:
  000000: Version: 1  File: libgcc_s.so.1  Cnt: 1
  0x0060:   Name: GCC_3.0  Flags: none  Version: 3
  0x0010: Version: 1  File: libc.so.6  Cnt: 3
  0x0090:   Name: GLIBC_2.9  Flags: none  Version: 5
  0x00a0:   Name: GLIBC_2.28  Flags: none  Version: 6
  0x00b0:   Name: GLIBC_2.2.5  Flags: none  Version: 8
"""


class Glibc(unittest.TestCase):
    def test_version_needs_only(self):
        self.assertEqual(requirements(NEEDS), ["2.2.5", "2.9", "2.28"])
        self.assertEqual(version("2.28"), version("2.28.0"))
        self.assertLess(version("2.28"), version("2.28.1"))
        self.assertEqual(requirements(NEEDS.replace("2 entries:", "1 entry:").split("000000:")[0]
                                      + NEEDS[NEEDS.index("0x0010:"):]), ["2.2.5", "2.9", "2.28"])

    def test_unmeasured_requirements(self):
        for data in ("", NEEDS + NEEDS, NEEDS.replace("Cnt: 3", "Cnt: 4"),
                     NEEDS.replace("GLIBC_", "OTHER_"), NEEDS.replace("GLIBC_2.9", "GLIBC_PRIVATE")):
            with self.assertRaises(ValueError):
                requirements(data)

    def test_each_binary_and_missing_evidence(self):
        with tempfile.TemporaryDirectory() as name, patch("subprocess.run") as tool:
            directory = Path(name)
            self.assertEqual(check(directory, "2.28")["status"], "INCOMPLETE")
            for file in ARTIFACTS:
                (directory / file).write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00")
            tool.return_value = subprocess.CompletedProcess([], 0, NEEDS, "")
            self.assertEqual(check(directory, "2.28")["status"], "PASS")
            self.assertEqual(tool.call_count, 5)
            self.assertEqual(check(directory, "2.27")["status"], "FAIL")
            (directory / ARTIFACTS[0]).write_bytes(b"not an ELF")
            self.assertEqual(check(directory, "2.28")["status"], "INCOMPLETE")
            tool.side_effect = subprocess.TimeoutExpired([], 30)
            self.assertEqual(check(directory, "2.28")["status"], "INCOMPLETE")


if __name__ == "__main__":
    unittest.main()
