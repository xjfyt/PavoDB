"""Exercise platform branches without a second compiler or any external process."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import coexist
import smoke


class NativeClients(unittest.TestCase):
    def test_unix_runtime_search_is_relative_to_the_executable(self):
        directory = Path("example build")
        for platform, suffix, origin in [
            ("darwin", ".dylib", "@loader_path"), ("linux", ".so", "$ORIGIN"),
        ]:
            with self.subTest(platform=platform), patch.object(smoke, "sys", platform=platform):
                library = smoke.library_path(directory)
                self.assertEqual(library, directory / ("libpavodb_ffi" + suffix))
                args = smoke.compile_command(library, Path("app"))
                self.assertIn("-lpavodb_ffi", args)
                self.assertIn(f"-Wl,-rpath,{origin}", args)

    @patch.object(smoke, "sys", platform="win32")
    def test_msvc_links_import_library_and_relocates_just_the_dll(self, _sys):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            target = root / "build output"
            target.mkdir()
            tmp = root / "example client"
            tmp.mkdir()
            dll = target / "pavodb_ffi.dll"
            dll.write_bytes(b"fixture")
            with patch.object(smoke.subprocess, "run") as build, \
                 patch.object(smoke.subprocess, "check_output") as run:
                run.return_value = b'{"columns":["n"],"rows":[[9223372036854775807]]}'
                smoke.check_native(target, tmp)
            args = build.call_args.args[0]
            self.assertEqual(args[0], "cl.exe")
            self.assertEqual(build.call_args.kwargs["cwd"], tmp)
            self.assertIn("/std:c11", args)
            self.assertEqual(args[args.index("/link") + 1:], [target / "pavodb_ffi.dll.lib"])
            exe = tmp / "pavodb-embed.exe"
            self.assertIn(f"/Fe{exe}", args[:args.index("/link")])
            self.assertEqual(run.call_args.args[0], [exe])
            self.assertEqual((tmp / dll.name).read_bytes(), b"fixture")

    def test_windows_export_rows(self):
        dump = """
        00000000 characteristics
        1 ordinal base
        3 number of names
        ordinal hint RVA      name
              1    0 000A1F00 pavodb_v1_open
             11    A 000B1F00 pavodb_v1_release = pavodb_v1_release
             12    B 000B1000 unexpected_vendor_symbol
        Summary
           1000 .data
        """
        self.assertEqual(coexist.windows_exports(dump),
                         {"pavodb_v1_open", "pavodb_v1_release", "unexpected_vendor_symbol"})

    def test_windows_rejects_unnamed_duplicate_or_forwarded_exports(self):
        for row in ["1     000A1F00 [NONAME]", "2 1 pavodb_v1_open (forwarded to lib.open)",
                    "1 0 000A1F00 foo\n2 1 000B1F00 foo"]:
            with self.subTest(row=row), self.assertRaises(AssertionError):
                coexist.windows_exports(row)

    def test_extra_exports_fail_audit(self):
        for platform, line in [("linux", "00000000 T unrelated"),
                               ("win32", "1 0 00000010 unrelated")]:
            with self.subTest(platform=platform), patch.object(coexist, "sys", platform=platform), \
                 patch.object(coexist, "output", return_value=line):
                with self.assertRaisesRegex(AssertionError, "unowned exports: .*unrelated"):
                    coexist.audit(Path("library"))


if __name__ == "__main__":
    unittest.main()
