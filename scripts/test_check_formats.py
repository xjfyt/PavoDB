"""Failure boundaries for the public CLI format matrix. No binaries required."""
from contextlib import redirect_stderr
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import call, patch

import check_formats as matrix


class FormatMatrix(unittest.TestCase):
    def setUp(self):
        self.root = self.new_directory()

    def new_directory(self):
        return Path(self.enterContext(tempfile.TemporaryDirectory())).resolve(strict=True)

    def test_refusal_alone_does_not_prove_preservation(self):
        before = matrix.Stamp("hash", 4, 5, (1, 2))
        for mode in matrix.POINT_MODES:
            for field, value in [("sha256", "other"), ("size", 3), ("mtime", 9), ("identity", (1, 3))]:
                after = before._replace(**{field: value})
                with (
                    self.subTest(mode=mode, field=field),
                    patch.object(matrix, "invoke", return_value=b""),
                    patch.object(matrix, "stamp", side_effect=[before, after]),
                ):
                    with self.assertRaisesRegex(matrix.Failure, "input changed"):
                        matrix.one(None, self.new_directory(), "base", mode, b"data", None)

    def test_failed_copy_must_not_publish_a_directory(self):
        (self.root / "output").mkdir()
        with patch.object(matrix, "invoke", return_value=b""):
            with self.assertRaisesRegex(matrix.Failure, "directory"):
                matrix.one(None, self.root, "future", "copy", b"bad", None)

    def test_duplicate_keys_or_type_changes_are_not_valid_replies(self):
        with self.assertRaisesRegex(matrix.Failure, "duplicate"):
            matrix.parse(b'{"ok":false,"ok":true}')
        for token in (b"NaN", b"-Infinity", b"Infinity", b"1e400"):
            with self.assertRaisesRegex(matrix.Failure, "non-finite"):
                matrix.parse(b'{"profile":{"timing":' + token + b'}}')
        with self.assertRaisesRegex(matrix.Failure, "unexpected changed"):
            matrix.fields({"changed": True}, changed=1)
        self.assertFalse(matrix.exact([[20.0]], [[20]]))

    def test_retry_both_write_modes_only_after_rebuild(self):
        for mode in matrix.POINT_MODES:
            sandbox = self.new_directory()
            p = sandbox / "input.pavo"
            args = ["--disk-session", p, "--write"]
            info = dict(type="done", format=2, nodes=2, edges=1, writable=True, hasIndexes=True,
                        revision=0, audits=1)
            if mode == "point-profiled":
                args.append("--profile-open")
                info["openAudit"] = dict(primaryKeys=2, nodes=2, propertyKeys=0, incomingKeys=1,
                                         outgoingKeys=1, edges=1, openNs=2, auditNs=1, edgePassNs=1,
                                         nodePassNs=0, finishNs=0)
            reply = json.dumps(info).encode() + b'\n{"type":"done","changed":1,"revision":1}\n'
            stdin = matrix.INFO + matrix.SET
            reason = "storage: point writer requires current v2 indexes; rebuild offline"
            responses = [b"", b'{"operation":"rebuild","ok":true}', reply]
            with (
                self.subTest(mode=mode),
                patch.object(matrix, "invoke", side_effect=responses) as run,
                patch.object(matrix, "post_read") as read,
            ):
                result = matrix.one(None, sandbox, "base", mode, b"data", None)
                self.assertEqual(result["result"], "denied")
                self.assertTrue(result["immutableRequired"] and result["rebuiltAndWrote"])
                self.assertEqual(run.call_args_list, [
                    call(None, sandbox, args, stdin, reason),
                    call(None, sandbox, ["--indexes", "rebuild", p]),
                    call(None, sandbox, args, stdin),
                ])
                self.assertEqual(read.call_args_list, [
                    call(None, p, False), call(None, p, True), call(None, p, True, score=21),
                ])

    def test_failure_redacts_logs_and_does_not_publish_or_overwrite_a_report(self):
        cli, fixtures, report = (self.root / name for name in ("cli", "fixtures", "report"))
        cli.write_bytes(b"cli")
        fixtures.write_bytes(b"fixtures")
        args = ["--cli", str(cli), "--fixtures", str(fixtures), "--report", str(report)]
        failed = subprocess.CompletedProcess([], 7, b"private output", b"private diagnostics")
        with patch.object(matrix.subprocess, "run", return_value=failed) as run:
            with redirect_stderr(io.StringIO()) as errors:
                self.assertEqual(matrix.main(args), 1)
            self.assertIn("fixtures / exit 7", errors.getvalue())
            self.assertNotIn("private", errors.getvalue())
            self.assertNotIn(str(self.root), errors.getvalue())
            self.assertFalse(report.exists())
            report.write_bytes(b"keep")
            with redirect_stderr(io.StringIO()):
                self.assertEqual(matrix.main(args), 1)
            self.assertEqual(report.read_bytes(), b"keep")
            run.assert_called_once()


if __name__ == "__main__":
    unittest.main()
