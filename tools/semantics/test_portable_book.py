"""Protect the exchange boundary even when the native tool is unavailable."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from portable_book import Book, exercise, sha


class PortableBook(unittest.TestCase):
    def test_require_original_bytes_and_fresh_destination(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(subprocess, "run") as native:
            base = Path(tmp)
            source = base / "incoming.pavo"
            source.write_bytes(b"synthetic")
            expected = sha(source)
            source.write_bytes(b"changed")
            dest = base / "work"
            for step in ("advance", "restore"):
                for checksum in (None, expected):
                    with self.assertRaisesRegex(ValueError, "sender"):
                        exercise(step, "unused", dest, source, checksum)
                    self.assertFalse(dest.exists())
            with self.assertRaises(ValueError):
                exercise("seed", "unused", dest, source, sha(source))
            with self.assertRaises(FileExistsError):
                exercise("seed", "unused", base)
            native.assert_not_called()

    def test_wrong_stage_and_silent_success_are_not_staleness(self):
        with patch.object(subprocess, "run") as native:
            book = Book("cli", "test.pavo")
            for rc, data in [(1, b'{"ok":false,"stage":"io"}'), (0, b'{"ok":true}'),
                             (0, b'{"ok":false,"stage":"stale"}')]:
                native.return_value = subprocess.CompletedProcess([], rc, data)
                with self.assertRaises(ValueError):
                    book.call("search", reject="stale")
            native.return_value = subprocess.CompletedProcess([], 1, b'{"ok":false,"stage":"stale"}')
            self.assertIsNone(book.call("search", reject="stale"))


if __name__ == "__main__":
    unittest.main()
