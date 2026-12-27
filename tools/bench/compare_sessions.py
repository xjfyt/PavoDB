"""Compare two pavo builds on the same private-copy disk sessions, in AB/BA order."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys

from bench import Failure, fingerprint, require
from disk_session import requests
from result_json import read_object
from workload_report import SIZES, exact, signature

DRIVER = Path(__file__).with_name("disk_session.py")
METER = Path(__file__).with_name("workload_process.py")
SIDES = ("baseline", "candidate")
# Windows 3.11 can use a 15.625 ms monotonic tick. Allow two ticks when
# comparing the child clock with host process or wall-clock intervals.
CLOCK_SLACK_SECONDS = 0.032


def schedule(pairs):
    require(pairs >= 2 and pairs % 2 == 0, "use an even number of pairs (at least 2)")
    for i in range(pairs):
        for side in SIDES if i % 2 == 0 else reversed(SIDES):
            yield i + 1, side


def measure(report, build, driver, spec, counts):
    exact(report["status"], "PASS", "session status")
    exact(report["revision"], build["revision"], "revision")
    exact(report["cliSha256"], build["sha256"], "binary")
    exact(report["driverSha256"], driver, "driver")
    exact(report["fixture"]["input"], spec, "fixture input")
    exact(report["planned"], counts, "planned operations")
    exact(report["verified"], counts, "verified operations")
    exact(report["remaining"], 0, "remaining operations")
    exact(report["limitBytes"], 128 * 2**20, "process limit")
    proc = report["process"]
    exact(proc["exit"], 0, "process exit")
    require(isinstance(report["initial"], dict), "invalid initial frame")
    info = dict(report["initial"])
    exact(info["audits"], 1, "audit count")
    elapsed = info.pop("openMs")
    require(type(elapsed) in (int, float) and 0 < elapsed < 2**64,
            "invalid open time")
    # Compare the entire initial frame except for the measured time. Different
    # limits or index state would no longer represent the same workload.
    context = {k: report[k] for k in ("os", "arch", "inputSha256", "fixture", "limitContext",
                                      "limitBytes", "driverSha256", "verified")}
    context.update(initial=info, rssSource=proc["rssSource"], ioSource=proc.get("ioSource"))
    seconds = proc["seconds"]
    require(type(seconds) in (int, float) and 0 < seconds < 2**64,
            "invalid process duration")
    require(elapsed / 1000 <= seconds + CLOCK_SLACK_SECONDS,
            "open time exceeds process duration")
    peak = proc["peakRssBytes"]
    require(type(peak) is int and peak > 0, "invalid peak RSS")
    sample = dict(openMs=elapsed, seconds=seconds, peakRssBytes=peak)
    source = proc.get("cpuSource")
    sources = {"Windows": "GetProcessTimes", "Linux": "wait4"}
    require(isinstance(report["os"], str) and report["os"] in sources,
            "unsupported CPU measurement platform")
    exact(source, sources[report["os"]], "CPU source")
    context["cpuSource"] = source
    for field in ("userCpuSeconds", "systemCpuSeconds"):
        value = proc.get(field)
        require(type(value) in (int, float) and 0 <= value < 2**64, f"invalid {field}")
        sample[field] = value
    sizes = proc.get("streamFileBytes")
    require(isinstance(sizes, dict) and set(sizes) == {"stdin", "stdout", "stderr", "total"}
            and all(type(n) is int and n >= 0 for n in sizes.values())
            and sizes["stdin"] > 0 and sizes["stdout"] > 0
            and sizes["total"] == sizes["stdin"] + sizes["stdout"] + sizes["stderr"],
            "invalid stream sizes")
    sample["streamFileBytes"] = sizes
    for field in ("readBytes", "physicalReadBytes"):
        if field in proc:
            require(type(proc[field]) is int and proc[field] >= 0, f"invalid {field}")
            sample[field] = proc[field]
    return context, sample


def summarize(runs):
    result = {}
    for side in SIDES:
        subset = [s for s in runs if s["side"] == side]
        result[side] = dict(medianOpenMs=statistics.median(s["openMs"] for s in subset),
                            maxPeakRssBytes=max(s["peakRssBytes"] for s in subset))
        result[side]["medianCpuSeconds"] = statistics.median(
            s["userCpuSeconds"] + s["systemCpuSeconds"] for s in subset)
        result[side]["maxStreamFileBytes"] = max(s["streamFileBytes"]["total"] for s in subset)
        if all("readBytes" in s for s in runs):
            result[side]["medianReadBytes"] = statistics.median(s["readBytes"] for s in subset)
    result["openRatio"] = result["candidate"]["medianOpenMs"] / result["baseline"]["medianOpenMs"]
    return result


def compare(args):
    order = list(schedule(args.pairs))
    spec = signature(args.scale, args.distribution)
    counts = Counter(kind for kind, _ in requests(spec))
    driver = fingerprint(DRIVER)
    meter = fingerprint(METER)
    builds = {}
    for side in SIDES:
        revision = getattr(args, side + "_revision")
        require(re.fullmatch("[0-9a-f]{40}", revision), "supply the full source commits")
        builds[side] = dict(revision=revision, sha256=fingerprint(getattr(args, side)))
    args.out.mkdir()
    runs = []
    common = None
    for pair, side in order:
        path = args.out / f"{pair:02}-{side}.json"
        build = builds[side]
        print(f"{pair}/{args.pairs} {side}", flush=True)
        # The driver installs a process-wide memory limit. Use a fresh driver
        # per run, including on Windows where it assigns itself to a Job.
        subprocess.run([sys.executable, DRIVER, "--workspace", args.workspace,
                        "--scale", args.scale, "--distribution", args.distribution,
                        "--cli", getattr(args, side), "--report", path,
                        "--revision", build["revision"]], check=True, stdin=subprocess.DEVNULL)
        try:
            report = read_object(path.read_bytes())
        except ValueError as exc:
            raise Failure("fail", f"{path.name}: {exc}") from exc
        exact(report.get("meterSha256"), meter, "process meter")
        context, sample = measure(report, build, driver, spec, counts)
        if common is None:
            common = context
        exact(context, common, "comparison inputs or measurement sources")
        runs.append(dict(pair=pair, side=side, report=path.name, **sample))
    for side, build in builds.items():
        exact(fingerprint(getattr(args, side)), build["sha256"], side)
    exact(fingerprint(DRIVER), driver, "session driver")
    exact(fingerprint(METER), meter, "process meter after run")
    result = dict(version=1, pairs=args.pairs, builds=builds, common=common, meterSha256=meter,
                  runs=runs, summary=summarize(runs))
    content = json.dumps(result, ensure_ascii=False, indent=2, allow_nan=False)
    with (args.out / "summary.json").open("x", encoding="utf-8") as output:
        output.write(content + "\n")
    print(json.dumps(result["summary"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for side in SIDES:
        parser.add_argument("--" + side, type=Path, required=True)
        parser.add_argument("--" + side + "-revision", required=True)
    parser.add_argument("--workspace", type=Path, required=True)
    parser.add_argument("--scale", choices=SIZES, required=True)
    parser.add_argument("--distribution", choices=("uniform", "long-tail"), required=True)
    parser.add_argument("--pairs", type=int, default=4)
    parser.add_argument("--out", type=Path, required=True, help="new directory for reports")
    try:
        compare(parser.parse_args())
    except (Failure, OSError, ValueError, KeyError, TypeError, OverflowError,
            subprocess.CalledProcessError) as e:
        parser.error(str(e))


if __name__ == "__main__":
    main()
