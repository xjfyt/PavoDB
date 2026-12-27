"""Compare individual and atomic point writes on a private K0 fixture copy."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import platform
import sys
import tempfile

from bench import Failure, fingerprint, require
from limit_worker import install
from result_json import read_object
from workload import TARGET, SUFFIX, revision, state
from workload_process import execute
from workload_report import exact, signature


def validate(result, fixture):
    for key in ("nodes", "edges"):
        exact(result[key], fixture[key], key)
    for key in ("rejectedTailAt", "reopenedRows"):
        exact(result[key], 4096, key)
    for key in ("openAndAuditMs", "reopenAndAuditMs"):
        elapsed = result[key]
        require(type(elapsed) in (float, int) and 0 < elapsed <= sys.float_info.max, key)
    require(isinstance(result["rounds"], list) and len(result["rounds"]) == 4, "expected ABBA")
    for r, width in zip(result["rounds"], (1, 64, 64, 1)):
        exact(r["rows"], 1024, "rows")
        exact(r["width"], width, "width")
        exact(r["commits"], 1024 // width, "commits")
        for key in ("writeNs", "encodedBytes"):
            require(type(r[key]) is int and r[key] > 0, key)
        exact(r["encodedBytes"], result["rounds"][0]["encodedBytes"], "payload size")


def run(args, report):
    worker = args.worker.resolve(strict=True)
    folder = args.workspace.resolve(strict=True)
    source = folder / "graph.pavo"
    marker = folder / ("workload-rebuilt.json" if args.scale == "large" else "workload-input.json")
    spec = signature(args.scale, args.distribution)
    before = state(source, spec)
    exact(read_object(marker.read_bytes()), before, "fixture")
    report.update(input=before, workerSha256=fingerprint(worker), limitBytes=128 * 2**20)
    report["limitContext"] = install(report["limitBytes"])
    with tempfile.TemporaryDirectory(dir=folder, prefix="batch-") as tmp:
        metrics, raw, error = execute([worker, source, Path(tmp) / "new.pavo"], tmp, timeout=3600)
        report.update(process=metrics, stderr=error)
        exact(state(source, spec), before, "source changed")
        exact(fingerprint(worker), report["workerSha256"], "worker changed")
        exact(metrics["exit"], 0, "worker exit")
        report["result"] = read_object(raw)
        validate(report["result"], spec)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--worker", type=Path, default=TARGET / "examples" / ("point_batch" + SUFFIX))
    p.add_argument("--workspace", type=Path, required=True)
    p.add_argument("--scale", choices=("small", "medium", "large"), required=True)
    p.add_argument("--distribution", choices=("uniform", "long-tail"), required=True)
    p.add_argument("--report", type=Path, required=True)
    args = p.parse_args()
    report = dict(status="FAIL", revision=revision(), utc=datetime.now(timezone.utc).isoformat(),
                  os=platform.system(), arch=platform.machine(), driverSha256=fingerprint(Path(__file__)))
    with args.report.open("x", encoding="utf-8") as output:
        try:
            run(args, report)
            report["status"] = "PASS"
        except (Failure, OSError, ValueError, TypeError, RuntimeError, KeyError) as exc:
            report["error"] = str(exc)
        finally:
            json.dump(report, output, indent=2, ensure_ascii=False, allow_nan=False)
    print(report["status"], report.get("error", ""))
    return int(report["status"] != "PASS")


if __name__ == "__main__":
    raise SystemExit(main())
