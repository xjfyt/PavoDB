"""Recovery checks must reject partial commits even if the guest booted."""
import hashlib
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from guest_recovery import archive, guest_files, validate


def transcript(new=False, partial=False):
    nodes = [[0, 1], [2, 1]] if new else [[0, 0], [1, 0]]
    edges = [[0, 0, 0], [0, 2, 2], [0, 3, 2]] if new != partial else [[0, 0, 0], [0, 1, 1]]
    verify = {"ok": True, "operation": "verify"}
    rows = [{"columns": ["id", "rev"], "rows": nodes},
            {"columns": ["src", "mark", "dst"], "rows": edges},
            verify, {"columns": [], "rows": []},
            {"columns": ["ok"], "rows": [[9]]}, verify]
    return "\r\n".join(["{}", "PAVO_RECOVERY", *map(json.dumps, rows), "PAVO_CHECKED"])


class Recovery(unittest.TestCase):
    def test_durable_boundary(self):
        self.assertEqual(validate(transcript(), "before"), "old")
        self.assertEqual(validate(transcript(True), "ack"), "new")
        for new in [False, True]:
            self.assertEqual(validate(transcript(new), "pending"), "new" if new else "old")
            with self.assertRaises(ValueError):
                validate(transcript(new, True), "pending")
            with self.assertRaises(ValueError):
                validate(transcript(new), "before" if new else "ack")

    def test_json_object_order_does_not_change_recovery(self):
        text = transcript().replace('{"ok": true, "operation": "verify"}',
                                    '{"operation": "verify", "ok": true}')
        self.assertNotEqual(text, transcript())
        self.assertEqual(validate(text, "before"), "old")

    def test_malformed_results_cannot_match_the_old_graph(self):
        for old, bad in [
            ("[[0, 0]", "[[false, 0]"),
            ("[0, 1, 1]", "[0, 1.0, 1]"),
            ('"ok": true', '"ok": 1'),
            ("[[9]]", "[[9.0]]"),
            ('"ok": true', r'"ok": false, "\u006fk": true'),
            ('"rows": [[0, 0]', '"rows": [], "rows": [[0, 0]'),
            ('"rows": [[0, 0]', r'"meta": {"id": 1, "\u0069d": 0}, "rows": [[0, 0]'),
            ("[[0, 0]", "[[0, 0, 0]"),
            ("[[9]]", "[9]"),
        ]:
            with self.subTest(bad=bad):
                text = transcript().replace(old, bad, 1)
                self.assertNotEqual(text, transcript())
                with self.assertRaises(ValueError):
                    validate(text, "before")

    def test_out_of_space_requires_failed_write_and_preserved_graph(self):
        self.assertEqual(validate("PAVO_FULL\n" + transcript(), "space"), "old")
        for text in [transcript(), "PAVO_FULL\n" + transcript(True)]:
            with self.assertRaises(ValueError):
                validate(text, "space")

    def test_both_index_checks_and_followup_write_must_succeed(self):
        for text in [transcript().replace("true", "false", 1),
                     transcript().replace("[[9]]", "[[null]]"), transcript()[:-1],
                     "PAVO_FAIL missing\n" + transcript()]:
            with self.assertRaises(ValueError):
                validate(text, "before")


class GuestImage(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.exe = self.root / "tool"
        self.exe.write_bytes(b"binary")
        self.args = SimpleNamespace(cli=self.exe, runner=self.exe, busybox=self.exe,
                                    virtio_blk=None, guest_lib64=None)

    @patch("guest_recovery.subprocess.check_output")
    def test_default_uses_host_dependencies(self, ldd):
        ldd.return_value = "libc.so.6 => /lib/libc.so.6 (0x123)\n"
        files = guest_files(self.args)
        self.assertEqual(ldd.call_count, 2)
        self.assertEqual(files["lib/libc.so.6"], Path("/lib/libc.so.6"))
        self.assertNotIn("virtio_blk.ko", files)
        ldd.return_value = "libc.so.6 => not found"
        with self.assertRaises(RuntimeError):
            guest_files(self.args)

    @patch("guest_recovery.subprocess.check_output")
    def test_staged_libs_do_not_mix_with_host_and_record_actual_bytes(self, ldd):
        base = self.root / "lib64"
        base.mkdir()
        self.args.guest_lib64 = base
        self.args.virtio_blk = self.root / "virtio_blk.ko"
        self.args.virtio_blk.write_bytes(b"module")
        (base / "ld-linux-x86-64.so.2").write_bytes(b"ld")
        with self.assertRaises(ValueError):
            guest_files(self.args)
        (base / "libc.so.6").write_bytes(b"libc")
        files = guest_files(self.args)
        ldd.assert_not_called()
        out = io.BytesIO()
        hashes = archive(out, files)
        self.assertEqual(set(hashes), {"init", "bin/busybox", "bin/pavo", "bin/pavo-runner",
                                       "virtio_blk.ko", "lib64/ld-linux-x86-64.so.2", "lib64/libc.so.6"})
        self.assertEqual(hashes["lib64/libc.so.6"], hashlib.sha256(b"libc").hexdigest())
        self.assertEqual(hashes["virtio_blk.ko"], hashlib.sha256(b"module").hexdigest())
        self.assertIn(b"insmod /virtio_blk.ko", out.getvalue())
        (base / "notes.txt").touch()
        with self.assertRaises(ValueError):
            guest_files(self.args)
