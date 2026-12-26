"""Build two trusted local Git revisions independently and cross-read saved search indexes."""
import hashlib
import json
import math
from pathlib import Path
import statistics
import subprocess

from bench import fingerprint, require
from compare_sessions import SIDES, schedule
from revision_probe import cli, compare_revisions, revision
from workload_report import exact

PROBE = Path(__file__).resolve().with_name("index_probe.rs")
SIZES = (112, 1120, 4480)
MODES = ("ef16", "ef64", "ef256", "lexical", "hybrid")
QUESTIONS = 48
TOP = 10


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
    def run(work, bins, pairs):
        return dict(sizes=[compare_size(work, bins, n, pairs) for n in SIZES])

    results = compare_revisions(args, __file__, PROBE, run)
    for item in results["sizes"]:
        print(item["documents"], json.dumps(item["summary"]))


if __name__ == "__main__":
    cli(__doc__, compare)
