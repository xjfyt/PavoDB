"""Alternate plain and cached K0 point reads on one audited snapshot in a 128 MiB process."""
from bench import require
from profile_sessions import driver, fixture, measured, natural, summarize
from workload_report import exact

# Entries, hits, misses, evictions, skipped after the measured 32 + 256 reads.
EXPECTED = {"single": [1, 287, 1, 0, 0], "rotate8": [8, 280, 8, 0, 0],
            "rotate32": [16, 0, 288, 272, 0], "unique": [16, 0, 288, 272, 0],
            "byteLimit": [0, 0, 288, 0, 288]}
ORDER = ["plain", "cached", "cached", "plain"] * 3
STAGES = {"cancel": "cancelled", "steps": "budget", "bytes": "budget"}


def series(raw, size):
    require(isinstance(raw, list) and len(raw) == size
            and all(type(n) is int and n >= 0 for n in raw), "invalid count or sample population")
    return raw


def timed_series(raw, size):
    # A few intervals may round down to zero. A zero median cannot rank a pair.
    require(summarize(series(raw, size))["p50"] > 0, "unmeasurable median latency")


def validate_case(name, case):
    runs = case["runs"]
    exact([run["mode"] for run in runs], ORDER, "six alternating pairs")
    exact(case["replay"]["calls"], 288, "independent replay")
    require(all(series(case["replay"]["usage"], 2)), "missing replay costs")
    reference = None
    for run in runs:
        natural(run["firstNs"], "first")
        series(run["fillNs"], 31)
        timed_series(run["steadyNs"], 256)
        stats = run["cache"]
        if run["mode"] == "cached":
            exact([stats[k] for k in ("entries", "hits", "misses", "evictions", "skipped")],
                  EXPECTED[name], "statement counters")
            exact([stats["maxEntries"], stats["maxBytes"]],
                  [16, 1 if name == "byteLimit" else 2**20], "cache limits")
            size = natural(stats["bytes"], "cache bytes")
            require(bool(size) == bool(stats["entries"]) and size <= stats["maxBytes"],
                    "inconsistent occupancy")
        else:
            exact(stats, None, "plain cache")
        recovery = run["recovery"]
        exact({k: v["stage"] for k, v in recovery.items()}, STAGES, "failure categories")
        costs = {k: series(v["usage"], 2) for k, v in recovery.items()}
        if reference is None:
            reference = costs
        exact(costs, reference, "failure debit stability")
        for entry in recovery.values():
            natural(entry["nextNs"], "first successful reuse")
            timed_series(entry.get("warmNs"), 32)
    result = {}
    for mode in ("plain", "cached"):
        group = [r for r in runs if r["mode"] == mode]
        result[mode] = {
            "firstNs": summarize([r["firstNs"] for r in group]),
            "steadyNs": summarize([n for r in group for n in r["steadyNs"]]),
            "pairSteadyNs": [summarize(r["steadyNs"]) for r in group],
            "reusedNs": {key: summarize([r["recovery"][key]["nextNs"] for r in group])
                         for key in STAGES},
            "warmNs": {key: summarize([n for r in group for n in r["recovery"][key]["warmNs"]])
                       for key in STAGES},
        }
    result["fasterPairs"] = sum(c["p50"] < p["p50"] for p, c in zip(
        result["plain"]["pairSteadyNs"], result["cached"]["pairSteadyNs"]))
    return result


def validate(payload, spec):
    exact(payload["format"], 1, "worker format")
    exact(payload["input"], spec, "input dimensions")
    natural(payload["openNs"], "openNs")
    exact(sorted(payload["cases"]), sorted(EXPECTED), "cache populations")
    bindings = payload["bindings"]
    exact({k: v["stage"] for k, v in bindings.items()},
          dict(prime=None, min=None, max=None, null=None, missing="bind", wrongType="bind",
               overflow="bind", extra=None, ordered=None), "parameter binding")
    for row in bindings.values():
        series(row["usage"], 2)
    diagnostic = payload["diagnostic"]
    fields, samples = diagnostic["fields"], diagnostic["rawNs"]
    exact(fields, ["parse", "bind", "plan", "lookup", "project", "consumer"], "diagnostic stages")
    require(isinstance(samples, list) and len(samples) == 256, "missing diagnostic samples")
    for row in samples:
        series(row, len(fields))
    return {"cases": {name: validate_case(name, payload["cases"][name]) for name in EXPECTED},
            "diagnosticNs": {key: summarize([r[i] for r in samples]) for i, key in enumerate(fields)}}


def run(args, report):
    with fixture(args, report, 128) as (spec, worker, source, tmp):
        payload = measured(report, [worker, source, args.scale, args.distribution], tmp)
        report["summary"] = validate(payload, spec)


if __name__ == "__main__":
    raise SystemExit(driver(__doc__, __file__, "statement_cache", run))
