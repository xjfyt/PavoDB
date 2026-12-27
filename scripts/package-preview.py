"""Build one native, tested archive from a locked release directory. Python 3.11+."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parent.parent
PACKAGES = ["pavodb", "pavodb-knowledge", "pavodb-server", "pavodb-ffi", "pavodb-runner"]
WINDOWS = sys.platform == "win32"
VERSION = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
# Format 1 of check-platform.py, matching tools/acceptance/run_core.py's FULL_CHECKS.
FULL_CHECKS = {"cli-paths", "c-abi", "exports", "http", "python", "viewer", "jsonl", "commit-crash",
               "docs", "platform-tests", "ffi-tests", "format", "lint", "workspace", "minimal", "build"}


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, timeout=120).decode().strip()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def notices():
    packages = [arg for package in PACKAGES for arg in ("-p", package)]
    tree = command("cargo", "tree", "--locked", "--prefix", "none", "--format", "{p}",
                   "-e", "normal,build", *packages)
    external = {line.removesuffix(" (*)") for line in tree.splitlines() if line and " (" not in line.removesuffix(" (*)")}
    target = re.search(r"host: (\S+)", command("rustc", "-vV")).group(1)
    metadata = json.loads(command("cargo", "metadata", "--locked", "--format-version", "1",
                                  "--filter-platform", target))
    texts = {}
    for package in metadata["packages"]:
        name = package["name"] + " v" + package["version"]
        if name not in external or not package["source"]:
            continue
        root = Path(package["manifest_path"]).parent
        docs = {f.name: f.read_bytes() for f in root.iterdir()
                if f.is_file() and f.name.lower().startswith(("license", "copying", "notice"))}
        if not docs and package["name"] in ("oxrdf", "oxttl"):
            # Both locked crates omit the repository's dual license in their archives.
            vcs = json.loads((root / ".cargo_vcs_info.json").read_text())["git"]["sha1"]
            if vcs != "7b54ff749c51baa729f7a733a2f02917823ff4a9":
                raise ValueError("review Oxigraph license for this revision")
            # https://github.com/oxigraph/oxigraph/blob/7b54ff749c51baa729f7a733a2f02917823ff4a9/LICENSE-MIT
            content = (ROOT / "scripts/Oxigraph-LICENSE-MIT.txt").read_bytes().replace(b"\r\n", b"\n")
            if sha(content) != "1f4f6736adc52ebfda18bb84947e0ef492bd86a408c0e83872efb75ed5e02838":
                raise ValueError("license digest mismatch")
            docs["LICENSE-MIT"] = content
        if not docs:
            raise ValueError("missing third-party license for " + name)
        texts[name] = name + " (" + package["license"] + ")\n" + "\n".join(
            file + "\n" + content.decode() for file, content in sorted(docs.items()))
    if not external or external != texts.keys():
        raise ValueError("incomplete dependency list " + str(external - texts.keys()))
    return "\n\n".join(texts[key] for key in sorted(texts)).encode()


def verify_clients(base, cli):
    """Test the staged bytes with only the two harnesses added to the temp tree."""
    clients = base / "clients"
    for name in ("python/check_disk_clients.py", "typescript/disk_consumer.ts"):
        # Archive construction uses the original explicit member list. Neither
        # harness nor any files from the temporary database are payloads.
        (clients / name).write_bytes((ROOT / "tools" / name).read_bytes())
    # Ignore PYTHONPATH and site packages so a source checkout cannot supply a
    # missing client. Keep the directory containing the staged script on sys.path.
    subprocess.run([sys.executable, "-E", "-S", "-B", "-X", "utf8", clients / "python/check_disk_clients.py",
                    "--check-import-series", "--cli", base / "bin" / cli], cwd=base, stdin=subprocess.DEVNULL,
                   stdout=subprocess.DEVNULL, check=True, timeout=180)


def read_report(path, kind):
    def unique(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError("duplicate report key")
        return obj

    def invalid_constant(_):
        raise ValueError("invalid JSON number")

    try:
        if not path.is_file():
            raise ValueError("expected a regular report file")
        return json.loads(path.read_bytes(), object_pairs_hook=unique, parse_constant=invalid_constant)
    except (OSError, ValueError, RecursionError) as error:
        raise ValueError(f"invalid or unreadable {kind} report") from error


def verify_platform(path, revision, lock, programs, files):
    """Bind the four platform-tested binaries to the bytes about to be staged."""
    doc = read_report(path, "platform")
    if (not isinstance(doc, dict) or type(doc.get("format")) is not int or doc["format"] != 1
            or doc.get("automated") != "PASS" or doc.get("profile") != "release"
            or doc.get("smokeOnly") is not False):
        raise ValueError("expected a passing full release platform report")
    checks = doc.get("checks")
    if (not isinstance(checks, list) or len(checks) != len(FULL_CHECKS)
            or any(not isinstance(row, dict) or row.get("status") != "PASS"
                   or not isinstance(row.get("id"), str) for row in checks)
            or {row["id"] for row in checks} != FULL_CHECKS):
        raise ValueError("incomplete platform checks")
    header = doc.get("platform")
    if (not isinstance(header, dict) or header.get("dirty") is not False or header.get("commit") != revision
            or header.get("lockSha256") != sha(lock) or header.get("system") != platform.system()
            or header.get("machine") != platform.machine()):
        raise ValueError("platform source, lock or host mismatch")
    if (ROOT / ".git").exists() and (command("git", "rev-parse", "HEAD") != revision
                                     or command("git", "status", "--porcelain")):
        raise ValueError("dirty or mismatched source checkout")
    artifacts = doc.get("artifacts")
    for label in ("pavo", "pavo-runner", "pavodb-server", "ffi"):
        name = programs[label]
        item = artifacts.get(label) if isinstance(artifacts, dict) else None
        if (not isinstance(item, dict) or item.get("name") != name
                or item.get("sha256") != sha(files["bin/" + name])):
            raise ValueError(f"platform binary mismatch: {label}")


def verify_companions(path, programs, files):
    """The preserved companions have copy digests only, without platform test results."""
    doc = read_report(path, "companion")
    names = [name for key, name in programs.items() if key in ("pavo-knowledge", "ffi-import")]
    if (not isinstance(doc, dict) or doc.keys() != {"platformChecked", "sha256"}
            or doc["platformChecked"] is not False or not isinstance(doc["sha256"], dict)
            or doc["sha256"].keys() != set(names)):
        raise ValueError("invalid companion report")
    for name in names:
        if doc["sha256"][name] != sha(files["bin/" + name]):
            raise ValueError(f"companion binary mismatch: {name}")


def package(directory, out, revision, *, check_clients=False, platform_report=None, companion_report=None):
    if not re.fullmatch("[0-9a-f]{40}", revision):
        raise ValueError("provide the exact source commit")
    if platform.machine().lower() not in ("x86_64", "amd64") or sys.platform not in ("win32", "linux"):
        raise ValueError("unsupported target")
    target = "windows-x86_64" if WINDOWS else "linux-x86_64-gnu"
    stem = f"pavodb-{VERSION}-{target}"
    programs = {name: name + (".exe" if WINDOWS else "") for name in
                ("pavo", "pavo-runner", "pavo-knowledge", "pavodb-server")}
    programs["ffi"] = "pavodb_ffi.dll" if WINDOWS else "libpavodb_ffi.so"
    if WINDOWS:
        programs["ffi-import"] = "pavodb_ffi.dll.lib"
    files = {"bin/" + name: (directory / name).read_bytes() for name in programs.values()}
    lock = (ROOT / "Cargo.lock").read_bytes()
    if platform_report is not None:
        verify_platform(platform_report, revision, lock, programs, files)
        sibling = platform_report.with_name("companions.json")
        if sibling != companion_report and (sibling.exists() or sibling.is_symlink()):
            verify_companions(sibling, programs, files)
    if companion_report is not None:
        verify_companions(companion_report, programs, files)
    files["include/pavodb.h"] = (ROOT / "crates/pavodb-ffi/include/pavodb.h").read_bytes()
    for path in ["python/pavodb.py", "python/inspect_disk.py", "typescript/pavodb.ts",
                 "typescript/disk.ts", "typescript/wire.ts", "typescript/package.json"]:
        files["clients/" + path] = (ROOT / "tools" / path).read_bytes()
    files["THIRD-PARTY-NOTICES.txt"] = notices()
    files["README.txt"] = f"""PavoDB {VERSION} · {target}
Source and documentation: https://github.com/xjfyt/PavoDB/tree/{revision}
Run from this directory: bin/pavo --version
Query: bin/pavo :memory: -c "RETURN 42 AS answer"
Experimental local use only. Back up original data. Do not expose services publicly.
开发预览版。请在可信本地副本上验证，保留原件。按需会话使用已有索引的 v2 图。
Python 客户端见 clients/python，TypeScript 客户端需要 Node.js 24 或更新版本。
""".encode()
    manifest = dict(version=VERSION, target=target, source=revision, rustc=command("rustc", "-V"),
                    profile="release", features="default", packages=PACKAGES,
                    lockSha256=sha(lock.replace(b"\r\n", b"\n")),
                    files={name: sha(data) for name, data in files.items()})
    files["manifest.json"] = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode()
    out.mkdir(parents=True, exist_ok=True)
    archive = out / (stem + (".zip" if WINDOWS else ".tar.gz"))
    with tempfile.TemporaryDirectory() as temp:
        base = Path(temp) / stem
        for name, data in files.items():
            path = base / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            if name.startswith("bin/"):
                path.chmod(0o755)
        if command(base / "bin" / programs["pavo"], "--version") != "pavo " + VERSION:
            raise ValueError("wrong CLI version")
        if check_clients:
            verify_clients(base, programs["pavo"])
        if WINDOWS:
            with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as z:
                for name in files:
                    z.write(base / name, stem + "/" + name)
        else:
            with tarfile.open(archive, "x:gz") as tar:
                for name in files:
                    item = tar.gettarinfo(base / name, arcname=stem + "/" + name)
                    item.uid = item.gid = 0
                    item.uname = item.gname = ""
                    with (base / name).open("rb") as reader:
                        tar.addfile(item, reader)
    # Verify the exact compressed payload rather than just the build directory.
    expected = {stem + "/" + name: sha(data) for name, data in files.items()}
    if WINDOWS:
        with zipfile.ZipFile(archive) as z:
            actual = [(i.filename, sha(z.read(i))) for i in z.infolist()]
    else:
        with tarfile.open(archive) as tar:
            actual = [(i.name, sha(tar.extractfile(i).read())) for i in tar if i.isfile()]
    if len(actual) != len(expected) or dict(actual) != expected:
        raise ValueError("archive did not round-trip")
    print(sha(archive.read_bytes()), archive.name)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--revision", required=True)
    p.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    p.add_argument("--out", type=Path, default=ROOT / "dist")
    p.add_argument("--platform-report", type=Path,
                   help="require a matching full release platform report and check any adjacent companions.json")
    p.add_argument("--companion-report", type=Path,
                   help="check pavo-knowledge and the Windows import library by copy hash only, "
                        "without claiming individual platform tests")
    p.add_argument("--check-clients", action="store_true",
                   help="exercise staged clients with the staged CLI and Node.js 24+ before archiving")
    args = p.parse_args()
    package(args.bin_dir, args.out, args.revision, check_clients=args.check_clients,
            platform_report=args.platform_report, companion_report=args.companion_report)
