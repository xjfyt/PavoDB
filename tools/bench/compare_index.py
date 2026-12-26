"""Build two trusted local Git revisions independently and cross-read saved search indexes."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import statistics
import subprocess
import tarfile
import tempfile

from bench import Failure, fingerprint, require
from compare_sessions import SIDES, schedule
from workload_report import exact

ROOT = Path(__file__).resolve().parents[2]
PROBE = Path(__file__).resolve().with_name("index_probe.rs")
SIZES = (112, 1120, 4480)
MODES = ("ef16", "ef64", "ef256", "lexical", "hybrid")
QUESTIONS = 48
TOP = 10


def revision(ref):
    require(re.fullmatch(r"HEAD|[0-9a-f]{7,40}", ref), "expected HEAD or a local commit hash")
    value = subprocess.check_output(
        ["git", "--no-replace-objects", "rev-parse", "--verify", ref + "^{commit}"],
        cwd=ROOT, text=True, timeout=30).strip()
    require(re.fullmatch("[0-9a-f]{40}", value), "expected a full commit hash")
    return value


def compile_probe(rev, folder):
    # Switching checkouts under the same Cargo target can reuse another
    # revision's path dependencies. Isolate both the sources and build tree.
    folder.mkdir()
    archive = folder / "src.tar"
    src = folder / "src"
    src.mkdir()
    with archive.open("xb") as blob:
        subprocess.run(["git", "--no-replace-objects", "archive", "--format=tar", rev],
                       stdout=blob, cwd=ROOT, check=True, timeout=120)
    with tarfile.open(archive, mode="r:") as tar:
        require(all(m.isdir() or m.isfile() for m in tar), "unexpected entry in Git archive")
        tar.extractall(src, filter="data")
    target = folder / "target"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target))
    subprocess.run(["cargo", "build", "--offline", "--locked", "--release", "-p", "pavodb", "--lib"],
                   cwd=src, env=env, check=True, timeout=1800)
    lib = target / "release" / "libpavodb.rlib"
    exe = folder / ("index_probe.exe" if os.name == "nt" else "index_probe")
    subprocess.run(["rustc", "--edition", "2024", "-C", "opt-level=3", "-D", "warnings",
                    "-L", f"dependency={lib.parent / 'deps'}", "--extern", f"pavodb={lib}",
                    PROBE, "-o", exe], env=env, cwd=src, check=True, timeout=300)
    compiler = subprocess.check_output(["rustc", "--version"], cwd=src, text=True, timeout=30)
    return exe, dict(revision=rev, compiler=compiler.strip(),
                     libSha256=fingerprint(lib), probeSha256=fingerprint(exe),
                     lockSha256=fingerprint(src / "Cargo.lock"))


def series(values, length):
    require(isinstance(values, list) and len(values) == length and
            all(type(t) is int and 0 <= t < 1 << 64 for t in values) and
            (not length or any(values)), "invalid timing series")
    return values


def measure(report, size, mode):
    exact(report["documents"], size, "document count")
    exact(report["mode"], mode, "mode")
    timed = mode == "build"
    samples = {"build": series(report["buildNs"], 5 if timed else 0)}
    searches = report["searchNs"]
    require(isinstance(searches, list) and len(searches) == len(MODES), "invalid mode count")
    for name, times in zip(MODES, searches):
        samples[name] = series(times, 3 * QUESTIONS if timed else 0)
    rows = report["rows"]
    require(isinstance(rows, list) and len(rows) == QUESTIONS * len(MODES), "missing questions")
    for i, result in enumerate(rows):
        require(isinstance(result, list) and len(result) == TOP, "incomplete top-k")
        seen = set()
        for row in result:
            require(isinstance(row, list) and len(row) == 4, "invalid search row")
            node, score, lexical, vector = row
            require(type(node) is int and 1 <= node <= size and node not in seen, "invalid node")
            seen.add(node)
            require(score is not None and (lexical is not None or vector is not None) and
                    all(x is None or (type(x) in (float, int) and math.isfinite(x))
                        for x in (score, lexical, vector)), "invalid search score")
            kind = MODES[i % len(MODES)]
            if kind.startswith("ef"):
                require(vector == score and lexical is None, "wrong vector score")
            elif kind == "lexical":
                require(lexical == score and vector is None, "wrong lexical score")
    # Include rank order, null channels and exact float encodings in the comparison.
    digest = hashlib.sha256(json.dumps(rows, separators=(",", ":"), allow_nan=False).encode()).hexdigest()
    return digest, samples


def distribution(values):
    ordered = sorted(values)
    return dict(count=len(values), medianNs=statistics.median(ordered),
                p95Ns=ordered[(len(ordered) * 95 + 99) // 100 - 1])


def compare_size(work, bins, size, pairs):
    indexes = {}
    runs = []
    common = None

    def execute(side, mode, path):
        nonlocal common
        report = work / f"{size}-{len(runs)}.json"
        subprocess.run([bins[side], str(size), mode, path, report], cwd=work,
                       stdin=subprocess.DEVNULL, check=True, timeout=300)
        digest, samples = measure(json.loads(report.read_bytes()), size, mode)
        context = dict(indexSha256=fingerprint(path), indexBytes=path.stat().st_size,
                       rankedRowsSha256=digest)
        require(context["indexBytes"] > 0, "empty index")
        if common is None:
            common = context
        exact(context, common, f"{size} {side} {mode} bytes or ranks")
        runs.append(dict(side=side, mode=mode, samplesNs=samples))

    for pair, side in schedule(pairs):
        indexes[side] = work / f"{size}-{side}-{pair}.pidx"
        execute(side, "build", indexes[side])
    for side, other in zip(SIDES, reversed(SIDES)):
        execute(side, "load", indexes[other])
    summary = {}
    for side in SIDES:
        group = [run["samplesNs"] for run in runs if run["side"] == side and run["mode"] == "build"]
        summary[side] = {name: distribution([v for sample in group for v in sample[name]])
                         for name in ("build", *MODES)}
    return dict(documents=size, common=common, runs=runs, summary=summary)


def compare(args):
    require(hasattr(tarfile, "data_filter"), "need Python with tarfile.data_filter")
    require(args.report.parent.is_dir() and not args.report.exists() and not args.report.is_symlink(),
            "use a new report path in an existing directory")
    commits = {side: revision(getattr(args, side)) for side in SIDES}
    require(len(set(commits.values())) == 2, "choose distinct commits")
    require(2 <= args.pairs <= 16 and args.pairs % 2 == 0, "use 2 to 16 pairs in even steps")
    driver = fingerprint(Path(__file__))
    probe = fingerprint(PROBE)
    builds, bins = {}, {}
    with tempfile.TemporaryDirectory(prefix="pavo-index-") as tmp:
        work = Path(tmp).resolve()
        for side in SIDES:
            bins[side], builds[side] = compile_probe(commits[side], work / side)
        exact(builds["candidate"]["compiler"], builds["baseline"]["compiler"], "compiler")
        sizes = [compare_size(work, bins, n, args.pairs) for n in SIZES]
        for side, path in bins.items():
            exact(fingerprint(path), builds[side]["probeSha256"], "probe after run")
    exact(fingerprint(PROBE), probe, "probe source after run")
    exact(fingerprint(Path(__file__)), driver, "driver after run")
    output = dict(version=1, os=platform.system(), arch=platform.machine(), pairs=args.pairs,
                  driverSha256=driver, probeSourceSha256=probe,
                  builds=builds, sizes=sizes)
    content = json.dumps(output, allow_nan=False)
    with args.report.open("x", encoding="utf-8") as stream:
        stream.write(content + "\n")
    for item in sizes:
        print(item["documents"], json.dumps(item["summary"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", default="HEAD")
    parser.add_argument("--pairs", type=int, default=4)
    parser.add_argument("--report", type=Path, required=True)
    try:
        compare(parser.parse_args())
    except (Failure, OSError, KeyError, ValueError, TypeError, OverflowError,
            subprocess.SubprocessError, tarfile.TarError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
