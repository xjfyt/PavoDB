"""Check the manual drill's safeguards and child handshake without filling a volume."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

from check_disk_space import CAPACITY, check_mount, pin_reply, require_fixture


class FixtureGuard(unittest.TestCase):
    def test_only_named_mount_root_with_exact_size(self):
        mount = "2 1 0:8 / /test rw,nosuid - tmpfs pavo-session-enospc rw,size=24576k,mode=700"
        check_mount("/test", mount, CAPACITY)
        for wrong in (mount.replace("tmpfs", "ext4"), mount.replace("enospc", "other"),
                      mount.replace("24576k", "245760k"), mount.replace(" / ", " /sub "),
                      mount.replace("/test", "/test-child"), ""):
            with self.subTest(wrong=wrong), self.assertRaises(RuntimeError):
                check_mount("/test", wrong, CAPACITY)
        with self.assertRaises(RuntimeError):
            check_mount("/test", mount, CAPACITY + 4096)

    def test_ordinary_temporary_directory_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(Path, "cwd", return_value=Path(tmp)):
            with self.assertRaises(RuntimeError):
                require_fixture()
            self.assertEqual(list(Path(tmp).iterdir()), [])


class PinReply(unittest.TestCase):
    @patch("check_disk_space.select.select", return_value=([1], [], []))
    def test_split_frame_and_broken_replies(self, _ready):
        stream = Mock()
        stream.read1.side_effect = [b"rea", b"dy\n"]
        self.assertEqual(pin_reply(stream), b"ready\n")
        for chunks in ([b"rea", b""], [b"ready\nextra\n"], [b"x" * 4096] * 17):
            with self.subTest(size=len(chunks)), self.assertRaises(RuntimeError):
                stream.read1.side_effect = chunks
                pin_reply(stream)

    @patch("check_disk_space.monotonic", side_effect=[0, 5, 31])
    @patch("check_disk_space.select.select", return_value=([1], [], []))
    def test_partial_frame_does_not_restart_deadline(self, ready, _clock):
        stream = Mock()
        stream.read1.return_value = b"r"
        with self.assertRaisesRegex(RuntimeError, "timed out"):
            pin_reply(stream)
        ready.assert_called_once_with([stream], [], [], 25)
        stream.read1.assert_called_once()


if __name__ == "__main__":
    unittest.main()
