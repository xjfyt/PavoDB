"""The manual space drill must reject unsuitable filesystems without writing."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from check_disk_space import CAPACITY, check_mount, require_fixture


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


if __name__ == "__main__":
    unittest.main()
