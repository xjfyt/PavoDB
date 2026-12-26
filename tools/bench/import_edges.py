"""Compare two builds of the in-memory import_edges example in alternating order."""
import argparse
import hashlib
import json
import platform
import statistics
import subprocess
from pathlib import Path

# Each sample reports (input rows, inserted rows, position after the call).
CASES = {
    "chain": (4096, 4096, 0),
    "out_star": (4096, 4096, 0),
    "in_star": (4096, 4096, 0),
    "first_commit": (4096, 4096, 1),
    "two_existing": (2, 0, 1),
    "all_existing": (4096, 0, 1),
    "append_4095": (4095, 4095, 1),
    "append_4096": (4096, 4096, 1),
    "append_commit": (4096, 4096, 2),
}


def validate(data):
    if (not isinstance(data, dict) or type(data.get("version")) is not int or data["version"] != 1
            or not isinstance(data.get("samples"), list) or len(data["samples"]) != len(CASES)):
        raise ValueError("expected all import_edges v1 cases")
    times = {}
    for sample, (name, expected) in zip(data["samples"], CASES.items()):
        if not isinstance(sample, dict) or sample.get("case") != name:
            raise ValueError(f"missing or reordered case {name}")
        counts = tuple(sample.get(k) for k in ("rows", "inserted", "position"))
        elapsed = sample.get("elapsedNs")
        if (any(type(n) is not int for n in counts) or counts != expected
                or type(elapsed) is not int or elapsed <= 0):
            raise ValueError(f"incorrect work or time in {name}")
        times[name] = elapsed
    return times


def sample(executable):
    proc = subprocess.run([executable], check=True, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, timeout=120)
    return validate(json.loads(proc.stdout))


def compare(baseline, candidate, rounds):
    builds = {"baseline": baseline, "candidate": candidate}
    hashes = {key: hashlib.sha256(path.read_bytes()).hexdigest() for key, path in builds.items()}
    for path in builds.values():
        sample(path)
    runs = []
    for i in range(rounds):
        order = list(builds) if i % 2 == 0 else list(reversed(builds))
        runs.append({key: sample(builds[key]) for key in order})
    summary = {}
    for name in CASES:
        medians = {key: statistics.median(run[key][name] for run in runs) for key in builds}
        summary[name] = dict(medianNs=medians, ratio=medians["candidate"] / medians["baseline"])
    for key, path in builds.items():
        if hashlib.sha256(path.read_bytes()).hexdigest() != hashes[key]:
            raise ValueError(f"{key} changed during benchmark")
    return dict(version=1, os=platform.system(), arch=platform.machine(), sha256=hashes,
                warmupPairs=1, rounds=rounds, summary=summary, runsNs=runs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=16)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if (not args.baseline.is_file() or not args.candidate.is_file() or args.report.exists()
            or args.rounds < 2 or args.rounds % 2):
        parser.error("supply two builds, an even number of pairs (at least 2) and a new report")
    results = compare(args.baseline.resolve(), args.candidate.resolve(), args.rounds)
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(results, out, indent=2, allow_nan=False)
    for case, metrics in results["summary"].items():
        t = metrics["medianNs"]
        print(f"{case:15} {t['baseline']/1e6:9.4f} -> {t['candidate']/1e6:9.4f} ms  "
              f"({metrics['ratio']:.3f}x)")
