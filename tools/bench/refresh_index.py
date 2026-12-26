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

SIZES = (128, 1280)
UPDATES, PER_UPDATE, K, PAGE = 25, 8, 10, 4
FINAL = UPDATES + 1


def _expect(record, **expected):
    if not isinstance(record, dict):
        raise ValueError("expected a report object")
    for key, value in expected.items():
        if type(record.get(key)) is not type(value) or record[key] != value:
            raise ValueError("missing or incorrect " + key)


def _coverage(snapshot, seq, documents, checkpoint=None):
    _expect(snapshot, documents=documents, dimension=16, lexical=seq, vector=seq,
            reasoning=seq, communities=seq)
    _expect(snapshot.get("view"), principal="guest")
    _expect(snapshot.get("checkpoint"), seq=seq)
    if checkpoint is not None:
        _expect(snapshot, format=1, checkpoint=checkpoint)
        _expect(snapshot["view"], validAt=1, knownAt=1)
        _expect(snapshot.get("rules"), version=1,
                enabled=["subClass", "subProperty", "domain", "range"])


def _check_replay(m, visible):
    receipts = m.get("receipts")
    if not isinstance(receipts, list) or len(receipts) != FINAL:
        raise ValueError("incomplete receipt series")
    cursors = []
    for seq, receipt in enumerate(receipts, 1):
        _expect(receipt, written=True)
        cursor = receipt.get("checkpoint")
        _expect(cursor, stream="suppliers", seq=seq)
        digest = cursor.get("digest")
        if not isinstance(digest, str) or not re.fullmatch(r"[a-f0-9]{64}", digest):
            raise ValueError("invalid receipt digest")
        cursors.append(cursor)
    if len({c["digest"] for c in cursors}) != FINAL:
        raise ValueError("repeated receipt digest")
    _coverage(m.get("initial"), 1, visible, cursors[0])
    _coverage(m.get("recovered"), FINAL, visible - 1, cursors[-1])
    # Include the original backup cursor and the last partial replay page.
    expected = cursors[::PAGE]
    if expected[-1] != cursors[-1]:
        expected.append(cursors[-1])
    replay = m.get("replay")
    if not isinstance(replay, list) or len(replay) != len(expected):
        raise ValueError("incomplete backup replay")
    for actual, cursor in zip(replay, expected):
        _expect(actual, stream="suppliers", seq=cursor["seq"], digest=cursor["digest"])
    _expect(m.get("duplicateReplay"), written=False, checkpoint=cursors[-1])
    _expect(m["duplicateReplay"]["checkpoint"], seq=FINAL)


def summarize(m, suppliers=None):
    """Read original 128-supplier reports or check a v2 run against its requested size."""
    _expect(m, seed=42, k=K, ef=64, page=PAGE)
    version = m.get("version")
    if type(version) is not int or version not in (1, 2):
        raise ValueError("unknown report version")
    if version == 1:
        # A legacy worker only supported the fixed profile, even if invoked
        # with extra arguments. Never infer a larger run from its output.
        if any(k in m for k in ("suppliers", "receipts", "initial", "replay", "duplicateReplay",
                                "queries", "matches", "denominator")):
            raise ValueError("unexpected v2 fields in a v1 report")
        size = SIZES[0]
    else:
        size = m.get("suppliers")
    if type(size) is not int or size not in SIZES or (
            suppliers is not None and (type(suppliers) is not int or size != suppliers)):
        raise ValueError("missing or mismatched supplier count")
    visible = size - size // 8
    if not isinstance(m.get("samples"), list) or len(m["samples"]) != UPDATES:
        raise ValueError("incomplete update series")
    windows = []
    matches = 0
    for seq, sample in enumerate(m["samples"], 2):
        _expect(sample, seq=seq, documents=visible - 1 + seq % 2)
        if type(sample.get("windowNs")) is not int or sample["windowNs"] < 0:
            raise ValueError("invalid refresh time")
        windows.append(sample["windowNs"])
        hits = sample.get("overlap")
        if not isinstance(hits, list) or len(hits) != PER_UPDATE or not all(
                type(n) is int and 0 <= n <= K for n in hits):
            raise ValueError("invalid overlap")
        matches += sum(hits)
    queries = UPDATES * PER_UPDATE
    denominator = queries * K
    if version == 1:
        _coverage(m.get("recovered"), FINAL, visible - 1)
    else:
        _expect(m, queries=queries, matches=matches, denominator=denominator)
        _check_replay(m, visible)
    for key in ("sourceBytes", "replicaBytes", "restoredBytes", "recoveryNs"):
        if type(m.get(key)) is not int or m[key] <= 0:
            raise ValueError("missing recovery or size data")
    return {"windowP95Ns": sorted(windows)[23], "recoveryNs": m["recoveryNs"],
            "matches": matches, "denominator": denominator, "recallAt10": matches / denominator,
            "filesBytes": m["sourceBytes"] + m["replicaBytes"] + m["restoredBytes"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--suppliers", type=int, choices=SIZES, help="supplier count (default 128)")
    parser.add_argument("--revision", help="full source commit for an extracted archive without .git")
    args = parser.parse_args()
    size = args.suppliers if args.suppliers is not None else SIZES[0]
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
    report = dict(status="failed", plannedSuppliers=size, plannedUpdates=UPDATES,
                  plannedQueries=UPDATES * PER_UPDATE, revision=revision,
                  platform=platform.platform(), started=datetime.now(timezone.utc).isoformat(),
                  sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                  lockSha256=hashlib.sha256((root / "Cargo.lock").read_bytes()).hexdigest())
    with args.report.open("x", encoding="utf-8") as out, tempfile.TemporaryDirectory() as temp:
        command = [binary, Path(temp) / "supplier"]
        if args.suppliers is not None:
            command.append(size)
        stats, data, diagnostic = execute(command, temp, timeout=300)
        report["process"] = stats
        try:
            if stats["exit"] != 0:
                raise ValueError("worker failed: " + diagnostic[:300])
            if (type(stats.get("writeBytes")) is not int or stats["writeBytes"] <= 0
                    or not isinstance(stats.get("ioSource"), str) or not stats["ioSource"]):
                raise ValueError("missing process write counters")
            report["measurement"] = json.loads(data)
            report["summary"] = summarize(report["measurement"], size)
            report["status"] = "pass"
            print(report["summary"], "writeBytes", stats["writeBytes"])
        except (ValueError, TypeError, KeyError) as exc:
            report["error"] = str(exc)
            print(exc)
        json.dump(report, out)
    return int(report["status"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
