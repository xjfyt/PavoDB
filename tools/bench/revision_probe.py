"""Offline build isolation and identity checks shared by the local Rust probes."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tarfile
import tempfile

from bench import Failure, fingerprint, require
from compare_sessions import SIDES
from workload_report import exact

ROOT = Path(__file__).resolve().parents[2]


def revision(ref):
    require(re.fullmatch(r"HEAD|[0-9a-f]{7,40}", ref), "expected HEAD or a local commit hash")
    value = subprocess.check_output(
        ["git", "--no-replace-objects", "rev-parse", "--verify", ref + "^{commit}"],
        cwd=ROOT, text=True, timeout=30).strip()
    require(re.fullmatch("[0-9a-f]{40}", value), "expected a full commit hash")
    # A ref named like an abbreviated object ID may resolve to another commit.
    require(ref == "HEAD" or value.startswith(ref), "unexpected commit prefix")
    return value


def compile_probe(rev, folder, source):
    # Switching checkouts under the same Cargo target can reuse another
    # revision's path dependencies. Isolate both the sources and build tree.
    folder.mkdir()
    archive = folder / "src.tar"
    src = folder / "src"
    src.mkdir()
    with archive.open("xb") as blob:
        # Cargo.lock uses text=auto. Avoid expanding LF to CRLF based on the
        # caller's Git settings so the same snapshot has the same lock digest.
        subprocess.run(["git", "--no-replace-objects", "-c", "core.autocrlf=false",
                        "-c", "core.eol=lf", "archive", "--format=tar", rev],
                       stdout=blob, cwd=ROOT, check=True, timeout=120)
    with tarfile.open(archive, mode="r:") as tar:
        require(tar.pax_headers.get("comment") == rev, "unexpected archive revision")
        require(all(m.isdir() or m.isfile() for m in tar), "unexpected entry in Git archive")
        tar.extractall(src, filter="data")
    target = folder / "target"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target))
    subprocess.run(["cargo", "build", "--offline", "--locked", "--release", "-p", "pavodb", "--lib"],
                   cwd=src, env=env, check=True, timeout=1800)
    lib = target / "release" / "libpavodb.rlib"
    exe = folder / (source.stem + (".exe" if os.name == "nt" else ""))
    subprocess.run(["rustc", "--edition", "2024", "-C", "opt-level=3", "-D", "warnings",
                    "-L", f"dependency={lib.parent / 'deps'}", "--extern", f"pavodb={lib}",
                    source, "-o", exe], env=env, cwd=src, check=True, timeout=300)
    compiler = subprocess.check_output(["rustc", "--version"], cwd=src, text=True, timeout=30)
    return exe, dict(revision=rev, compiler=compiler.strip(),
                     libSha256=fingerprint(lib), probeSha256=fingerprint(exe),
                     lockSha256=fingerprint(src / "Cargo.lock"))


def compare_revisions(args, driver, probe, run):
    """Run the same standalone Rust source on two clean local library builds."""
    require(hasattr(tarfile, "data_filter"), "need Python with tarfile.data_filter")
    require(args.report.parent.is_dir() and not args.report.exists() and not args.report.is_symlink(),
            "use a new report path in an existing directory")
    commits = {side: revision(getattr(args, side)) for side in SIDES}
    require(len(set(commits.values())) == 2, "choose distinct commits")
    require(2 <= args.pairs <= 16 and args.pairs % 2 == 0, "use 2 to 16 pairs in even steps")
    sources = {"driverSha256": Path(driver), "probeSourceSha256": probe,
               "builderSha256": Path(__file__)}
    signatures = {k: fingerprint(path) for k, path in sources.items()}
    builds, bins = {}, {}
    with tempfile.TemporaryDirectory(prefix="pavo-probe-") as tmp:
        work = Path(tmp).resolve()
        for side in SIDES:
            bins[side], builds[side] = compile_probe(commits[side], work / side, probe)
        exact(builds["candidate"]["compiler"], builds["baseline"]["compiler"], "compiler")
        results = run(work, bins, args.pairs)
        for side, path in bins.items():
            exact(fingerprint(path), builds[side]["probeSha256"], "probe after run")
    for key, path in sources.items():
        exact(fingerprint(path), signatures[key], key + " after run")
    output = dict(version=1, os=platform.system(), arch=platform.machine(), pairs=args.pairs,
                  builds=builds, **signatures, **results)
    content = json.dumps(output, allow_nan=False)
    with args.report.open("x", encoding="utf-8") as stream:
        stream.write(content + "\n")
    return results


def cli(description, compare):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", default="HEAD")
    parser.add_argument("--pairs", type=int, default=4)
    parser.add_argument("--report", type=Path, required=True)
    try:
        compare(parser.parse_args())
    except (Failure, OSError, KeyError, ValueError, TypeError, OverflowError,
            subprocess.SubprocessError, tarfile.TarError) as error:
        parser.error(str(error))
