"""Compare parsing, point reads and bounded traversals on two trusted local revisions."""
import json
from pathlib import Path
import statistics
import subprocess

from bench import require
from compare_sessions import SIDES, schedule
from revision_probe import cli, compare_revisions
from workload_report import exact


PROBE = Path(__file__).resolve().with_name("query_probe.rs")
EMPTY = (("none", 4000), ("short", 2400), ("longName", 1000), ("literalDollar", 1800))
CASES = {"prepare": EMPTY, "execute": EMPTY,
         "reads": (("pointDirect", 2000), ("pointPrepared", 2000)),
         "page": (("pageDirect", 100), ("pagePrepared", 100))}


def positive(n):
    return type(n) is int and 0 < n < 2**64


def measure(raw, mode):
    require(mode in CASES and type(raw) is dict and set(raw) == {"mode", "cases"}
            and raw["mode"] == mode and type(raw["cases"]) is list
            and len(raw["cases"]) == len(CASES[mode]), "invalid probe results")
    values = {}
    for (name, iterations), row in zip(CASES[mode], raw["cases"]):
        require(type(row) is dict and set(row) == {"name", "iterations", "samplesNs", "usage"}
                and row["name"] == name and type(row["iterations"]) is int
                and row["iterations"] == iterations, "unexpected case or sample size")
        samples, usage = row["samplesNs"], row["usage"]
        require(type(samples) is list and len(samples) == 8 and all(map(positive, samples)),
                "invalid sample series")
        if name.endswith("Prepared"):
            require(type(usage) is dict and set(usage) == {"steps", "bytes"}
                    and all(map(positive, usage.values())), "invalid budget observations")
        else:
            require(usage is None, "unexpected budget observations")
        values[name] = dict(ns=statistics.median(samples) / iterations,
                            usage=usage, samplesNs=samples)
    return values


def unique(fields):
    obj = dict(fields)
    require(len(fields) == len(obj), "duplicate JSON key")
    return obj


def compare_mode(work, bins, mode, pairs):
    runs = []
    for pair, side in schedule(pairs):
        data = subprocess.check_output([bins[side], mode], stdin=subprocess.DEVNULL,
                                       cwd=work, timeout=300)
        measured = measure(json.loads(data, object_pairs_hook=unique), mode)
        runs.append(dict(pair=pair, side=side, cases=measured))
    summary = {}
    for name, iterations in CASES[mode]:
        times, usage = {}, {}
        for side in SIDES:
            series = [r["cases"][name] for r in runs if r["side"] == side]
            times[side] = [case["ns"] for case in series]
            usage[side] = series[0]["usage"]
            for item in series[1:]:
                exact(item["usage"], usage[side], f"{mode} {side} budget")
        before, after = (times[s] for s in SIDES)
        summary[name] = dict(iterations=iterations, baselineNs=statistics.median(before),
                             candidateNs=statistics.median(after), usage=usage,
                             pairedRatio=statistics.median(b / a for a, b in zip(before, after)))
    return dict(runs=runs, summary=summary)


def compare(args):
    def run(work, bins, pairs):
        return dict(modes={k: compare_mode(work, bins, k, pairs) for k in CASES})

    results = compare_revisions(args, __file__, PROBE, run)
    for mode, result in results["modes"].items():
        print(mode, json.dumps(result["summary"]))


if __name__ == "__main__":
    cli(__doc__, compare)
