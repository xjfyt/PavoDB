"""Exercise revision isolation and result publication without needing a Git checkout."""
import json
import tarfile
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench import Failure, fingerprint
from compare_sessions import SIDES
import revision_probe as probe


class RevisionComparison(unittest.TestCase):
    def test_hash_named_ref_must_resolve_to_the_requested_prefix(self):
        sha = "1234567" + "8" * 33
        with patch.object(probe.subprocess, "check_output", return_value=sha + "\n"):
            for ref in ("HEAD", sha[:7], sha):
                self.assertEqual(probe.revision(ref), sha)
            for other in ("abcdef0", "0" * 40):
                with self.subTest(other=other), self.assertRaisesRegex(Failure, "commit prefix"):
                    probe.revision(other)

    def test_archive_pins_eol_and_checks_commit_before_build(self):
        def wrong_snapshot(cmd, *, stdout, **kwargs):
            self.assertEqual(cmd[-3:], ["archive", "--format=tar", "a" * 40])
            options = [v for k, v in zip(cmd, cmd[1:]) if k == "-c"]
            self.assertIn("core.autocrlf=false", options)
            self.assertIn("core.eol=lf", options)
            with tarfile.open(fileobj=stdout, mode="w", pax_headers={"comment": "b" * 40}) as tar:
                tar.addfile(tarfile.TarInfo("Cargo.lock"))

        with TemporaryDirectory() as tmp, patch.object(probe.subprocess, "run",
                                                       side_effect=wrong_snapshot) as run:
            with self.assertRaisesRegex(Failure, "archive revision"):
                probe.compile_probe("a" * 40, Path(tmp) / "base", None)
            run.assert_called_once()
            self.assertFalse((Path(tmp) / "base/src/Cargo.lock").exists())

    def test_distinct_snapshots_same_driver_and_probe(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            report = root / "report.json"
            args = SimpleNamespace(report=report, baseline="a" * 40, candidate="b" * 40, pairs=2)
            source = root / "test.rs"
            source.write_bytes(b"same code")

            def compile_one(rev, folder, src):
                self.assertEqual(src, source)
                folder.mkdir()
                exe = folder / "probe"
                exe.write_text(rev, encoding="ascii")
                return exe, dict(revision=rev, compiler="same", probeSha256=fingerprint(exe))

            def check(work, bins, pairs):
                self.assertEqual(pairs, 2)
                for key in SIDES:
                    self.assertEqual(bins[key].parent, work / key)
                    self.assertEqual(bins[key].read_text("ascii"), getattr(args, key))
                return dict(checks=[1, 2])

            with patch.object(probe, "compile_probe", side_effect=compile_one), \
                    patch.object(probe, "revision", side_effect=lambda x: x):
                def changed(work, bins, pairs):
                    bins["baseline"].write_bytes(b"changed after run")
                    return dict(checks=[])

                with self.assertRaisesRegex(Failure, "probe after run"):
                    probe.compare_revisions(args, __file__, source, changed)
                self.assertFalse(report.exists())
                probe.compare_revisions(args, __file__, source, check)
                raw = report.read_bytes()
                data = json.loads(raw)
                self.assertEqual(data["checks"], [1, 2])
                self.assertEqual(data["probeSourceSha256"], fingerprint(source))
                self.assertEqual(data["builderSha256"], fingerprint(Path(probe.__file__)))
                for name in SIDES:
                    self.assertEqual(data["builds"][name]["revision"], getattr(args, name))
                with self.assertRaisesRegex(Failure, "new report"):
                    probe.compare_revisions(args, __file__, source, check)
                self.assertEqual(report.read_bytes(), raw)

    def test_invalid_inputs_never_build(self):
        with TemporaryDirectory() as tmp, patch.object(probe, "compile_probe") as compile_one, \
                patch.object(probe, "revision", side_effect=lambda x: x):
            report = Path(tmp) / "report.json"
            for a, b, n in [("a", "a", 2), ("a", "b", 1), ("a", "b", 3), ("a", "b", 18)]:
                args = SimpleNamespace(report=report, baseline=a, candidate=b, pairs=n)
                with self.subTest(a=a, b=b, n=n), self.assertRaises(Failure):
                    probe.compare_revisions(args, __file__, None, None)
            compile_one.assert_not_called()
            self.assertFalse(report.exists())
