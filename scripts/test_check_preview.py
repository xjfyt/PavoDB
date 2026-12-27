"""Synthetic archives only. No compiler, packaged programs or network required."""
from contextlib import redirect_stderr, redirect_stdout
import gzip
import hashlib
from io import BytesIO, StringIO
import json
from pathlib import Path
import platform
import runpy
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

from check_preview import ROOT, main, payload

REVISION = "ab" * 20


def sha(data):
    return hashlib.sha256(data).hexdigest()


@unittest.skipUnless(sys.version_info >= (3, 11), "preview tooling requires Python 3.11")
class Preview(unittest.TestCase):
    def setUp(self):
        import tomllib

        self.channel = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.builder = runpy.run_path(str(ROOT / "scripts/package-preview.py"))

    def build(self, verify, report=None, *, head=REVISION, status="", companion_report=None):
        # No real compiler or programs. Test the staging and failure paths.
        build = self.root / "release"
        build.mkdir(exist_ok=True)
        for name in payload(self.builder["WINDOWS"]):
            if name.startswith("bin/"):
                (build / Path(name).name).write_bytes(name.encode())
        package = self.builder["package"]
        path = None
        if report is not None:
            path = self.root / "platform.json"
            path.write_text(report if isinstance(report, str) else json.dumps(report), encoding="utf-8")
        self.checked_cli = False

        def command(*args):
            if args[0] == "git":
                self.assertIsNotNone(report)
                return {("rev-parse", "HEAD"): head, ("status", "--porcelain"): status}[args[1:]]
            if args[-1] == "--version":
                self.checked_cli = True
                cli = args[0]
                if report is not None:
                    # Simulate a subsequent feature build overwriting the release directory.
                    (build / cli.name).write_bytes(b"rebuilt")
                self.assertEqual(cli.parent.name, "bin")
                self.assertEqual(cli.read_bytes(), ("bin/" + cli.name).encode())
                return "pavo " + self.builder["VERSION"]
            return f"rustc {self.channel} (test)"

        with patch.dict(package.__globals__, notices=lambda: b"test", command=command), \
                redirect_stdout(StringIO()):
            package(build, self.root / "out", REVISION, check_clients=verify, platform_report=path,
                    companion_report=companion_report)

    def platform_report(self):
        windows = self.builder["WINDOWS"]
        names = {key: key + (".exe" if windows else "") for key in ("pavo", "pavo-runner", "pavodb-server")}
        names["ffi"] = "pavodb_ffi.dll" if windows else "libpavodb_ffi.so"
        ids = ("cli-paths c-abi exports http python viewer jsonl commit-crash "
               "docs platform-tests ffi-tests format lint workspace minimal build").split()
        return dict(format=1, profile="release", automated="PASS", smokeOnly=False,
                    platform=dict(commit=REVISION, dirty=False, system=platform.system(), machine=platform.machine(),
                                  lockSha256=sha((ROOT / "Cargo.lock").read_bytes())),
                    checks=[dict(id=key, status="PASS") for key in ids],
                    artifacts={key: dict(name=name, sha256=sha(("bin/" + name).encode()))
                               for key, name in names.items()})

    def blocked(self, report, **kwargs):
        with self.assertRaises(ValueError):
            self.build(False, report, **kwargs)
        self.assertFalse(self.checked_cli)
        self.assertFalse(list((self.root / "out").glob("*")))

    def companions(self):
        names = (["pavo-knowledge.exe", "pavodb_ffi.dll.lib"] if self.builder["WINDOWS"]
                 else ["pavo-knowledge"])
        return dict(platformChecked=False, sha256={name: sha(("bin/" + name).encode()) for name in names})

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_adjacent_companions_are_required_when_present(self):
        platform_doc = self.platform_report()
        path = self.root / "companions.json"
        doc = self.companions()
        extra = self.root / "copy.json"
        extra.write_text(json.dumps(doc), encoding="utf-8")
        for name in doc["sha256"]:
            wrong = dict(doc, sha256={**doc["sha256"], name: "0" * 64})
            path.write_text(json.dumps(wrong), encoding="utf-8")
            self.blocked(platform_doc)
            self.blocked(platform_doc, companion_report=extra)
        path.write_bytes(extra.read_bytes())
        self.build(False, platform_doc)
        self.assertTrue(self.checked_cli)
        self.archive, = (self.root / "out").iterdir()
        self.verify(sha(self.archive.read_bytes()), 0, "PASS")

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_explicit_companions_require_only_matching_copy_digests(self):
        path = self.root / "explicit.json"
        doc = self.companions()
        self.blocked(None, companion_report=path)
        for bad in [dict(doc, platformChecked=True), dict(doc, platformChecked=0), dict(doc, sha256={}),
                    dict(doc, sha256={**doc["sha256"], "unexpected": "0" * 64})]:
            path.write_text(json.dumps(bad), encoding="utf-8")
            self.blocked(None, companion_report=path)
        path.write_text('{"platformChecked":true,' + json.dumps(doc)[1:], encoding="utf-8")
        self.blocked(None, companion_report=path)
        path.write_text(json.dumps(doc), encoding="utf-8")
        self.build(False, companion_report=path)
        self.assertTrue(self.checked_cli)

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_full_platform_report_binds_all_four_programs_before_launch(self):
        doc = self.platform_report()
        for label, item in doc["artifacts"].items():
            for bad in (None, dict(item, name="other"), dict(item, sha256="0" * 64)):
                with self.subTest(label=label, bad=bad):
                    self.blocked(dict(doc, artifacts={**doc["artifacts"], label: bad}))
        self.build(False, doc)
        self.assertTrue(self.checked_cli)
        self.archive, = (self.root / "out").iterdir()
        self.verify(sha(self.archive.read_bytes()), 0, "PASS")

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_platform_gate_rejects_smoke_incomplete_dirty_and_ambiguous_reports(self):
        doc = self.platform_report()
        checks = doc["checks"]
        for change in [dict(format=True), dict(automated="FAIL"), dict(profile="debug"), dict(smokeOnly=0),
                       dict(smokeOnly=True, checks=checks[:8]), dict(checks=checks[:-1]),
                       dict(checks=checks[:-1] + checks[:1]),
                       dict(checks=[dict(checks[0], status="FAIL"), *checks[1:]])]:
            self.blocked(dict(doc, **change))
        for key, bad in [("dirty", True), ("dirty", 0), ("commit", "0" * 40), ("lockSha256", "0" * 64),
                         ("machine", "other"), ("system", "other")]:
            self.blocked(dict(doc, platform={**doc["platform"], key: bad}))
        raw = json.dumps(doc)
        self.blocked(raw.replace('"dirty": false', '"dirty": true, "dirty": false'))
        self.blocked('{"extra":NaN,' + raw[1:])
        if (ROOT / ".git").exists():
            self.blocked(doc, head="0" * 40)
            self.blocked(doc, status=" M Cargo.toml")

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_client_check_uses_staged_files_and_excludes_harnesses(self):
        def observe(argv, *, cwd, check, **kwargs):
            self.assertTrue(check)
            self.assertIn("-E", argv)
            self.assertIn("-S", argv)
            self.assertEqual(argv[-4], cwd / "clients/python/check_disk_clients.py")
            self.assertEqual(argv[-3], "--check-import-series")
            self.assertEqual(argv[-2], "--cli")
            self.assertEqual(argv[-1].parent, cwd / "bin")
            self.assertEqual(argv[-1].read_bytes(), ("bin/" + argv[-1].name).encode())
            for name in ["python/pavodb.py", "python/inspect_disk.py", "python/check_disk_clients.py",
                         "typescript/disk.ts", "typescript/pavodb.ts", "typescript/wire.ts",
                         "typescript/disk_consumer.ts"]:
                self.assertEqual((cwd / "clients" / name).read_bytes(),
                                 (ROOT / "tools" / name).read_bytes())

        with patch("subprocess.run", side_effect=observe) as run:
            self.build(True)
        self.assertEqual(run.call_count, 1)
        self.archive, = (self.root / "out").iterdir()
        self.verify(sha(self.archive.read_bytes()), 0, "PASS")

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_staged_python_client_missing_series_api_fails_before_cli_or_node(self):
        run = subprocess.run

        def stale_sdk(argv, *, cwd, **kwargs):
            with (cwd / "clients/python/pavodb.py").open("ab") as sdk:
                sdk.write(b"\ndel preview_import_series\n")
            return run(argv, cwd=cwd, stderr=subprocess.PIPE, **kwargs)

        with patch("subprocess.run", side_effect=stale_sdk), self.assertRaises(subprocess.CalledProcessError) as error:
            self.build(True)
        self.assertIn(b"cannot import name 'preview_import_series'", error.exception.stderr)
        self.assertEqual(list((self.root / "out").iterdir()), [])

    @unittest.skipUnless(platform.machine().lower() in ("x86_64", "amd64")
                         and sys.platform in ("win32", "linux"), "native preview target")
    def test_failed_client_check_leaves_no_archive_and_default_does_not_run_clients(self):
        with patch("subprocess.run", side_effect=RuntimeError("client mismatch")) as run:
            with self.assertRaisesRegex(RuntimeError, "client mismatch"):
                self.build(True)
            self.assertEqual(list((self.root / "out").iterdir()), [])
            self.build(False)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(len(list((self.root / "out").iterdir())), 1)

    def sample(self, windows):
        target = "windows-x86_64" if windows else "linux-x86_64-gnu"
        version = self.builder["VERSION"]
        self.stem = f"pavodb-{version}-{target}"
        self.archive = self.root / (self.stem + (".zip" if windows else ".tar.gz"))
        self.data = {name: name.encode() for name in payload(windows)}
        self.manifest = dict(version=version, target=target, source=REVISION,
                             rustc=f"rustc {self.channel} (test)", profile="release", features="default",
                             packages=self.builder["PACKAGES"],
                             lockSha256=sha((ROOT / "Cargo.lock").read_bytes().replace(b"\r\n", b"\n")),
                             files={name: sha(data) for name, data in self.data.items()})

    def write(self, raw=None, extra=None):
        entries = list(self.data.items())
        entries.append(("manifest.json", raw if raw is not None else json.dumps(self.manifest).encode()))
        if self.archive.suffix == ".zip":
            with zipfile.ZipFile(self.archive, "w", zipfile.ZIP_DEFLATED) as package:
                for name, data in entries:
                    package.writestr(f"{self.stem}/{name}", data)
        else:
            with tarfile.open(self.archive, "w:gz") as package:
                for name, data in entries:
                    member = tarfile.TarInfo(f"{self.stem}/{name}")
                    member.mode = 0o755 if name.startswith("bin/") else 0o644
                    member.size = len(data)
                    package.addfile(member, BytesIO(data))
                if extra is not None:
                    package.addfile(extra)
        return sha(self.archive.read_bytes())

    def verify(self, digest, expected, message, revision=REVISION):
        out = StringIO()
        with redirect_stdout(out), redirect_stderr(out):
            status = main([str(self.archive), "--sha256", digest, "--revision", revision])
        self.assertEqual(status, expected, out.getvalue())
        self.assertIn(message, out.getvalue())

    def test_both_formats_are_host_independent(self):
        for windows in (True, False):
            self.sample(windows)
            self.assertEqual(len(self.data), 15 if windows else 14)
            self.verify(self.write().upper(), 0, "PASS", REVISION.upper())
            self.assertFalse((self.root / self.stem).exists())

    def test_expected_identity_is_mandatory(self):
        self.sample(True)
        digest = self.write()
        self.verify("0" * 64, 1, "archive SHA256")
        self.verify(digest, 1, "source", "0" * 40)
        for args in (["--revision", REVISION], ["--sha256", digest],
                     ["--sha256", digest, "--revision", "abc1234"]):
            with redirect_stderr(StringIO()), self.assertRaises(SystemExit) as error:
                main([str(self.archive), *args])
            self.assertEqual(error.exception.code, 2)

    def test_incomplete_archives_fail_even_with_matching_outer_digest(self):
        for windows in (True, False):
            self.sample(windows)
            self.write()
            content = self.archive.read_bytes()
            for fragment in (content[:3], content[:-1]):
                self.archive.write_bytes(fragment)
                self.verify(sha(fragment), 1, "FAIL")

    def test_complete_gzip_still_requires_both_tar_end_blocks(self):
        self.sample(False)
        self.write()
        data = gzip.decompress(self.archive.read_bytes())
        with tarfile.open(fileobj=BytesIO(data), mode="r:") as package:
            last = package.getmembers()[-1]
        end = last.offset_data + ((last.size + 511) // 512) * 512
        self.assertEqual(data[end:], bytes(len(data) - end))
        for broken in (data[:-1], data[:end + 512], data[:end] + b"!" + data[end + 1:]):
            compressed = gzip.compress(broken)
            self.archive.write_bytes(compressed)
            self.verify(sha(compressed), 1, "padding")

    def test_toolchain_version_must_match(self):
        self.sample(True)
        self.manifest["rustc"] = "rustc 1.0.0 (test)"
        self.verify(self.write(), 1, "rustc")

    def test_manifest_and_payload_have_independent_checks(self):
        self.sample(True)
        for field in ("features", "profile", "target", "version", "packages", "rustc", "lockSha256"):
            original = self.manifest[field]
            self.manifest[field] = "wrong"
            self.verify(self.write(), 1, field)
            self.manifest[field] = original
        self.data["bin/pavo.exe"] = b"changed"
        self.verify(self.write(), 1, "bin/pavo.exe")
        del self.manifest["files"]["README.txt"]
        self.verify(self.write(), 1, "manifest files")
        self.verify(self.write(b'{"files":{}, "files":{}}'), 1, "duplicate manifest")

    def test_missing_unlisted_duplicate_and_link_members(self):
        self.sample(True)
        del self.data["bin/pavodb_ffi.dll.lib"]
        del self.manifest["files"]["bin/pavodb_ffi.dll.lib"]
        self.verify(self.write(), 1, "missing member")
        self.sample(False)
        for name in ("README.txt", "../extra"):
            self.verify(self.write(extra=tarfile.TarInfo(f"{self.stem}/{name}")), 1, "unexpected")
        del self.data["bin/pavo"]
        link = tarfile.TarInfo(f"{self.stem}/bin/pavo")
        link.type = tarfile.SYMTYPE
        link.linkname = "pavo-runner"
        self.verify(self.write(extra=link), 1, "non-file")


if __name__ == "__main__":
    unittest.main()
