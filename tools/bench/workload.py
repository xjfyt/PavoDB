"""Run PavoDB K0 graph workloads in private processes. See workload.md for limits."""
import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile

from bench import Failure, fingerprint, require
from result_json import read_object
from workload_process import execute
from workload_report import SIZES, empty_counts, exact, signature, validate

ROOT = Path(__file__).resolve().parents[2]
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release"
SUFFIX = ".exe" if os.name == "nt" else ""
STAGES = ("prepare", "seed", "rebuild", "verify", "read", "reopen", "concurrent", "point")
ERRORS = (Failure, ValueError, OSError, KeyError, IndexError, TypeError)


def plan(stage, scale):
    prepare = ["seed", "rebuild"] if scale == "large" else ["prepare"]
    if stage == "all":
        return prepare + ["verify", "read", "reopen"] + ([] if scale == "large" else ["concurrent"])
    return prepare if stage == "prepare" else [stage]


def command(stage, args, path):
    if stage == "seed":
        return [args.seed_worker, path, args.scale, args.distribution]
    if stage == "rebuild":
        return [args.cli, "--indexes", "rebuild", path, "--max-graph-bytes", "4294967296"]
    return [args.worker, stage, path, args.scale, args.distribution, str(args.samples)]


def revision():
    try:
        return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, timeout=10,
                                       stderr=subprocess.DEVNULL, text=True).strip()
    except (OSError, subprocess.SubprocessError):
        return None


def state(path, expected):
    require(path.is_file() and not path.is_symlink(), "missing or linked synthetic database")
    return {"input": expected, "bytes": path.stat().st_size, "sha256": fingerprint(path)}


def run_stage(args, name, item, root, expected):
    path = root / "graph.pavo"
    marker = root / "workload-input.json"
    rebuilt = root / "workload-rebuilt.json"
    if name not in ("seed", "prepare"):
        existing = rebuilt if rebuilt.exists() else marker
        require(existing.is_file() and not existing.is_symlink(), "missing workload marker")
        before = state(path, expected)
        exact(read_object(existing.read_bytes()), before, "workspace input or digest")
        item["fileBefore"] = before
        if name == "rebuild":
            require(not rebuilt.exists(), "this fixture was already rebuilt")

    cmd = command(name, args, path)
    exe = cmd[0].resolve(strict=True)
    item.update(command=[exe.name, *[p.name if isinstance(p, Path) else p for p in cmd[1:]]],
                executableSha256=fingerprint(exe))
    metrics, output, error = execute([exe, *cmd[1:]], root, timeout=args.timeout)
    item["process"] = metrics
    item["stdoutBytes"] = len(output)
    if error:
        item["diagnostic"] = error
    if not output:
        raise Failure("fail", f"{name} produced no report, exit {metrics['exit']}")
    payload = read_object(output)
    item["worker"] = payload
    after = state(path, expected)
    item["fileAfter"] = after
    item["counts"] = validate(name, payload, expected, args.samples, after["bytes"])
    counts = item["counts"]
    require(metrics["exit"] == 0 and "timeoutSeconds" not in metrics
            and not counts["notSuccessful"] and not counts["warmupFailures"],
            f"{name} failed, exit {metrics['exit']}")
    if name in ("prepare", "seed", "rebuild"):
        with (rebuilt if name == "rebuild" else marker).open("x", encoding="utf-8") as file:
            json.dump(after, file)
    else:
        exact(after, item["fileBefore"], "read-only file after stage")
    if name == "read" and args.scale == "medium" and args.samples >= 1000:
        readings = payload["result"]["measurements"]
        item["provisionalTargets"] = {
            "pointP95AtMost2ms": readings["point"]["latencyNs"]["p95"] <= 2_000_000,
            "twoHopP95AtMost30ms": readings["twoHop"]["latencyNs"]["p95"] <= 30_000_000,
        }
    if name in ("verify", "point") and args.external_limit_bytes:
        result = payload["result"]
        logical = (result["point"] if name == "point" else result)["logicalBytes"]
        item["logicalBytesExceedDeclaredLimit"] = (
            logical > args.external_limit_bytes)


def exercise(args, root, publish):
    stages = plan(args.stage, args.scale)
    expected = signature(args.scale, args.distribution)
    skip = {}
    if args.stage == "all" and args.scale == "large":
        skip["concurrent"] = "run separately inside a hard memory limit with --stage concurrent"
    report = {
        "status": "running", "startedUtc": datetime.now(timezone.utc).isoformat(),
        "revision": args.revision or revision(), "lockSha256": fingerprint(ROOT / "Cargo.lock"),
        "driverSha256": fingerprint(Path(__file__)), "os": platform.platform(),
        "architecture": platform.machine(), "logicalCPUs": os.cpu_count(),
        "python": platform.python_version(), "input": expected, "samples": args.samples,
        "smokeOnly": args.samples < 1000, "skipped": skip,
        "cache": "fresh process per stage, sequential file digest before reads, OS cache not flushed",
        "redbCacheBytesPerHandle": 16 << 20, "externalLimitBytes": args.external_limit_bytes,
        "externalLimitContext": args.limit_context, "driverEnforcesLimit": False,
        "freeDiskBytesBefore": shutil.disk_usage(root).free,
        "stages": {stage: {"status": "pending", "counts": empty_counts(stage, args.samples)}
                   for stage in stages},
    }

    def save():
        report["totals"] = {
            key: sum(stage["counts"][key] for stage in report["stages"].values())
            for key in empty_counts("read", 1)
        }
        publish(report)

    save()
    for name in stages:
        item = report["stages"][name]
        item["status"] = "running"
        save()
        print(f"Measuring {name} ({args.scale}, {args.distribution})", file=sys.stderr, flush=True)
        try:
            run_stage(args, name, item, root, expected)
            item["status"] = "complete"
            missing = [f for f in ("peakRssBytes", "readBytes", "writeBytes")
                       if item["process"].get(f) is None]
            if missing:
                item["missingMetrics"] = missing
        except ERRORS as error:
            item.update(status="failed", error=str(error)[:2048])
            # Later read stages are independent. Stop after failed setup or
            # verification rather than benchmarking a partial/wrong fixture.
            if name in ("prepare", "seed", "rebuild", "verify"):
                break
        save()
    items = report["stages"].values()
    if any(s["status"] != "complete" for s in items):
        report["status"] = "failed"
    elif skip or any("missingMetrics" in s for s in items):
        report["status"] = "partial"
    else:
        report["status"] = "complete"
    report["finishedUtc"] = datetime.now(timezone.utc).isoformat()
    save()
    return report


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--worker", type=Path, default=TARGET / "examples" / ("workload" + SUFFIX))
    p.add_argument("--seed-worker", type=Path,
                   default=TARGET / "examples" / ("workload_seed" + SUFFIX))
    p.add_argument("--cli", type=Path, default=TARGET / ("pavo" + SUFFIX))
    p.add_argument("--scale", choices=SIZES, default="small")
    p.add_argument("--distribution", choices=("uniform", "long-tail"), default="uniform")
    p.add_argument("--stage", choices=("all",) + STAGES, default="all")
    p.add_argument("--samples", type=int, default=1000)
    p.add_argument("--timeout", type=int, default=7200, help="seconds per process")
    p.add_argument("--workspace", type=Path, help="NEW directory on creation, existing on replay")
    p.add_argument("--report", type=Path, help="new JSON report, updated between stages")
    p.add_argument("--revision", help="source revision for a build shipped without Git metadata")
    p.add_argument("--external-limit-bytes", type=int, help="record an externally enforced limit")
    p.add_argument("--limit-context", help="which external limiter applies, for reporting only")
    args = p.parse_args(argv)
    if not 1 <= args.samples <= 10_000 or args.timeout < 1:
        p.error("expected 1..10000 samples and a positive timeout")
    if args.external_limit_bytes is not None and args.external_limit_bytes < 1:
        p.error("expected a positive external limit")
    if not args.workspace and (args.stage != "all" or args.scale == "large"):
        p.error("provide --workspace to retain the fixture for separate stages")
    with ExitStack() as stack:
        if args.workspace:
            root = args.workspace.absolute()
            if args.stage in ("prepare", "seed", "all"):
                root.mkdir()
            require(root.is_dir() and not root.is_symlink(), "invalid workspace directory")
        else:
            root = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="pavo-workload-")))
        report = stack.enter_context(args.report.open("x", encoding="utf-8")) if args.report else None

        def publish(data):
            if report:
                report.seek(0)
                json.dump(data, report, ensure_ascii=False)
                report.truncate()
                report.flush()

        result = exercise(args, root, publish)
        summary = {k: result[k] for k in ("status", "smokeOnly", "totals", "skipped")}
        print(json.dumps(summary if report else result))
        return int(result["status"] == "failed")


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except ERRORS as error:
        print(f"Workload failed ({error})", file=sys.stderr)
        raise SystemExit(1)
