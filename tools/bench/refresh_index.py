"""Check 25 alternating supplier ACL changes and a full backup replay."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import platform
import re
import subprocess
import tempfile

from workload_process import execute


def summarize(m):
    if (m["version"], m["seed"], m["k"], m["ef"], m["page"]) != (1, 42, 10, 64, 4):
        raise ValueError("wrong profile")
    if len(m["samples"]) != 25:
        raise ValueError("incomplete update series")
    windows = []
    matches = 0
    for seq, sample in enumerate(m["samples"], 2):
        if sample["seq"] != seq or sample["documents"] != 111 + seq % 2:
            raise ValueError("incorrect scope after grant change")
        if type(sample["windowNs"]) is not int or sample["windowNs"] < 0:
            raise ValueError("invalid refresh time")
        windows.append(sample["windowNs"])
        hits = sample["overlap"]
        if len(hits) != 8 or not all(type(n) is int and 0 <= n <= 10 for n in hits):
            raise ValueError("invalid overlap")
        matches += sum(hits)
    recovered = m["recovered"]
    if (recovered["checkpoint"]["seq"] != 26 or recovered["documents"] != 111
            or recovered["dimension"] != 16 or recovered["view"]["principal"] != "guest"
            or any(recovered[k] != 26 for k in ("lexical", "vector", "reasoning", "communities"))):
        raise ValueError("inconsistent restored snapshot")
    for key in ("sourceBytes", "replicaBytes", "restoredBytes", "recoveryNs"):
        if type(m[key]) is not int or m[key] <= 0:
            raise ValueError("missing recovery or size data")
    return {"windowP95Ns": sorted(windows)[23], "recoveryNs": m["recoveryNs"],
            "matches": matches, "denominator": 2000, "recallAt10": matches / 2000,
            "filesBytes": m["sourceBytes"] + m["replicaBytes"] + m["restoredBytes"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--revision", help="full source commit for an extracted archive without .git")
    args = parser.parse_args()
    binary = args.worker.resolve(strict=True)
    root = Path(__file__).resolve().parents[2]
    revision = args.revision
    if (root / ".git").exists():
        head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        if revision is not None and revision != head:
            parser.error("--revision does not match this checkout")
        revision = head
    if not re.fullmatch(r"[a-f0-9]{40}", revision or ""):
        parser.error("source archive needs --revision with the full commit")
    report = dict(status="failed", plannedUpdates=25, plannedQueries=200, revision=revision,
                  platform=platform.platform(), started=datetime.now(timezone.utc).isoformat(),
                  sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                  lockSha256=hashlib.sha256((root / "Cargo.lock").read_bytes()).hexdigest())
    with args.report.open("x", encoding="utf-8") as out, tempfile.TemporaryDirectory() as temp:
        stats, data, diagnostic = execute([binary, Path(temp) / "supplier"], temp, timeout=300)
        report["process"] = stats
        try:
            if stats["exit"] != 0:
                raise ValueError("worker failed: " + diagnostic[:300])
            if not stats.get("writeBytes") or not stats.get("ioSource"):
                raise ValueError("missing process write counters")
            report["measurement"] = json.loads(data)
            report["summary"] = summarize(report["measurement"])
            report["status"] = "pass"
            print(report["summary"], "writeBytes", stats["writeBytes"])
        except (ValueError, TypeError, KeyError) as exc:
            report["error"] = str(exc)
            print(exc)
        json.dump(report, out)
    return int(report["status"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
