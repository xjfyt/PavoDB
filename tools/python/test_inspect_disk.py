"""Parameter validation must precede opening a database or producing a snapshot."""
import argparse
from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import inspect_disk


class InspectDisk(unittest.TestCase):
    def test_nested_values_preserve_types_and_decoded_names(self):
        params = inspect_disk.parse_params(
            r'{"\u540d":"甲\ud83e\udd9a","values":[null,true,{"lo":-9223372036854775808,'
            r'"hi":9223372036854775807,"f":0.5}],"ID":2,"id":1}')
        self.assertEqual(params, {"名": "甲🦚", "values": [None, True, {
            "lo": -(2**63), "hi": 2**63 - 1, "f": 0.5}], "ID": 2, "id": 1})
        self.assertIs(params["values"][1], True)
        self.assertEqual(inspect_disk.parse_params("{}"), {})

    def test_reject_values_that_cannot_be_sent(self):
        for text in ["null", "[]", "2", "{", '{"a":' + "[" * 1100 + "]" * 1100 + "}",
                     '{"n":9223372036854775808}', '{"n":-9223372036854775809}',
                     '{"x":NaN}', '{"x":Infinity}', '{"x":1e999}',
                     r'{"\ud800":1}', r'{"a":["\udfff"]}']:
            with self.subTest(text=text), self.assertRaises(argparse.ArgumentTypeError):
                inspect_disk.parse_params(text)

    def test_invalid_cli_parameters_do_not_launch_or_write(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(inspect_disk, "DiskSession") as db:
            dest = Path(tmp) / "snapshot.html"
            for text in [r'{"id":1,"id":1}', r'{"id":1,"\u0069d":2}', "null",
                         r'{"list":[{"同":1,"\u540c":"private-value"}]}']:
                stderr = StringIO()
                with self.subTest(text=text), redirect_stderr(stderr), self.assertRaises(SystemExit) as e:
                    inspect_disk.main(["example.pavo", "--cli", "pavo", "--query", "RETURN 1",
                                       "--params", text, "--output", str(dest)])
                self.assertEqual(e.exception.code, 2)
                self.assertIn("argument --params", stderr.getvalue())
                self.assertNotIn("private-value", stderr.getvalue())
                self.assertFalse(dest.exists())
            db.assert_not_called()
