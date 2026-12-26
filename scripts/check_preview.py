"""Check a PavoDB preview without extracting or running it. Use a trusted checkout, Python 3.11+."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import runpy
import stat
import sys
import tarfile
import zipfile
import zlib

ROOT = Path(__file__).resolve().parent.parent
MANIFEST = "manifest.json"


def payload(windows):
    names = {"bin/" + tool + (".exe" if windows else "") for tool in
             ("pavo", "pavo-runner", "pavo-knowledge", "pavodb-server")}
    names.update({"bin/pavodb_ffi.dll", "bin/pavodb_ffi.dll.lib"} if windows
                 else {"bin/libpavodb_ffi.so"})
    return names | {
        "include/pavodb.h", "THIRD-PARTY-NOTICES.txt", "README.txt",
        "clients/python/pavodb.py", "clients/python/inspect_disk.py",
        "clients/typescript/pavodb.ts", "clients/typescript/disk.ts",
        "clients/typescript/wire.ts", "clients/typescript/package.json",
    }


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate manifest key")
    return result


def inspect(source, windows, stem):
    remaining = {stem + "/" + name for name in payload(windows) | {MANIFEST}}
    digests = {}
    manifest = None
    with (zipfile.ZipFile(source) if windows else tarfile.open(fileobj=source, mode="r:gz")) as package:
        for item in (package.infolist() if windows else package):
            if windows:
                name = item.orig_filename
                regular = (name == item.filename and not item.external_attr & 0x10
                           and stat.S_IFMT(item.external_attr >> 16) in (0, stat.S_IFREG))
            else:
                name = item.name
                regular = item.isfile() and not item.issparse()
            if not regular or name not in remaining:
                raise ValueError(f"unexpected, duplicate or non-file member {name!r}")
            remaining.remove(name)
            relative = name[len(stem) + 1:]
            if not windows and relative.startswith("bin/") and not item.mode & 0o100:
                raise ValueError(f"missing executable bit on {relative}")
            with (package.open(item) if windows else package.extractfile(item)) as data:
                if relative == MANIFEST:
                    raw = data.read(65537)
                    if len(raw) > 65536:
                        raise ValueError("manifest exceeds 64 KiB")
                    manifest = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
                else:
                    digests[relative] = hashlib.file_digest(data, "sha256").hexdigest()
            if not remaining and not windows:
                # Do not ask tarfile for another header. Its iterator consumes
                # the first end block and can treat a broken header as EOF.
                package.fileobj.seek(package.offset)
                limit = tarfile.RECORDSIZE + tarfile.BLOCKSIZE
                tail = package.fileobj.read(limit + 1)  # reach gzip's CRC too
                if (not 2 * tarfile.BLOCKSIZE <= len(tail) <= limit
                        or len(tail) % tarfile.BLOCKSIZE or any(tail)):
                    raise ValueError("unexpected data or invalid tar padding")
                break
    if remaining:
        raise ValueError("missing member " + min(remaining))
    return manifest, digests


def check(archive, sha256, revision):
    windows = archive.name.endswith(".zip")
    if not windows and not archive.name.endswith(".tar.gz"):
        raise ValueError("expected a Windows .zip or Linux .tar.gz")
    target = "windows-x86_64" if windows else "linux-x86_64-gnu"
    # Read the trusted builder's constants only. The build stays behind its __main__ guard.
    builder = runpy.run_path(str(ROOT / "scripts/package-preview.py"))
    version = builder["VERSION"]
    lock = (ROOT / "Cargo.lock").read_bytes().replace(b"\r\n", b"\n")
    expected = dict(version=version, target=target, source=revision, profile="release",
                    features="default", packages=builder["PACKAGES"], lockSha256=builder["sha"](lock))
    with archive.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != sha256:
            raise ValueError("archive SHA256 mismatch")
        source.seek(0)
        manifest, digests = inspect(source, windows, f"pavodb-{version}-{target}")
    if not isinstance(manifest, dict) or manifest.keys() != expected.keys() | {"files", "rustc"}:
        raise ValueError("invalid manifest fields")
    for key, value in expected.items():
        if manifest[key] != value:
            raise ValueError(f"manifest {key} mismatch")
    import tomllib

    toolchain = tomllib.loads((ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"))
    channel = re.escape(toolchain["toolchain"]["channel"])
    rustc = manifest["rustc"]
    if not isinstance(rustc, str) or not re.fullmatch(rf"rustc {channel}(?: [^\r\n]+)?", rustc):
        raise ValueError("manifest rustc mismatch")
    files = manifest["files"]
    if not isinstance(files, dict) or files.keys() != digests.keys():
        raise ValueError("manifest files mismatch")
    for name, digest in digests.items():
        if files[name] != digest:
            raise ValueError(f"SHA256 mismatch for {name}")
    return f"PASS PavoDB {version} {target} {revision} ({len(digests)} files + manifest)"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--sha256", required=True, help="trusted SHA256 of the complete archive")
    parser.add_argument("--revision", required=True, help="expected full source commit")
    args = parser.parse_args(argv)
    if sys.version_info < (3, 11):
        parser.error("Python 3.11+ required")
    for name, length in (("sha256", 64), ("revision", 40)):
        if not re.fullmatch(rf"[0-9a-fA-F]{{{length}}}", getattr(args, name)):
            parser.error(f"--{name} must contain {length} hexadecimal digits")
    try:
        print(check(args.archive, args.sha256.lower(), args.revision.lower()))
    except (OSError, ValueError, EOFError, RuntimeError, zipfile.BadZipFile, tarfile.TarError, zlib.error) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
