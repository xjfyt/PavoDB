"""One private round of exact vs indexed retrieval and recovery."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile

from result_json import read_object
from workload_process import execute


def _counts(record, **expected):
    # Python compares booleans and integral floats equal to integer counters.
    return isinstance(record, dict) and all(
        type(record.get(k)) is int and record[k] == v for k, v in expected.items())


def validate(measurement, size, count):
    m = measurement
    if count < 1 or not _counts(m, seed=42, warmup=5):
        raise ValueError("invalid sample plan")
    if (not _counts(m, version=1, sourceDocuments=size, queries=count, dimension=16,
                    ef=64, k=10, failures=0) or m["distance"] != "cosine"):
        raise ValueError("unexpected measurement shape")
    if not _counts(m, denominator=count * 10, scoreMismatches=0):
        raise ValueError("incomplete sample or score disagreement")
    overlaps = m["perQueryOverlap"]
    if (not isinstance(overlaps, list) or len(overlaps) != count
            or any(type(x) is not int or x < 0 or x > 10 for x in overlaps)
            or not _counts(m, matches=sum(overlaps)) or type(m["recall"]) not in (float, int)
            or m["recall"] != m["matches"] / m["denominator"]):
        raise ValueError("invalid recall denominator")
    for op in ("exactNs", "indexedNs"):
        raw = m[op]["raw"]
        if (not isinstance(raw, list) or len(raw) != count
                or any(type(x) is not int or x < 0 for x in raw)):
            raise ValueError("incomplete samples")
        values = sorted(raw)
        if not _counts(m[op], max=values[-1]):
            raise ValueError("incomplete samples")
        for p in (50, 95, 99):
            if not _counts(m[op], **{f"p{p}": values[(count * p + 99) // 100 - 1]}):
                raise ValueError("percentile mismatch")
    for label, seq in (("initial", 1), ("final", 2)):
        info = m[label]
        documents = size - (size + 7) // 8 - 2 * (seq - 1)
        if (not _counts(info, dimension=16, documents=documents, lexical=seq,
                        vector=seq, reasoning=seq, communities=seq)
                or not _counts(info["checkpoint"], seq=seq)):
            raise ValueError("coverage does not match committed change")
    if (any(type(m[k]) is not int for k in ("cacheBytes", "observedStaleWindowNs", "refreshNs"))
            or m["cacheBytes"] <= 0 or not 0 <= m["refreshNs"] <= m["observedStaleWindowNs"]):
        raise ValueError("missing index or stale-window measurement")


def measure_writes(binary, root, docs, payload, rows):
    if type(payload) is not int or payload < 1:
        raise ValueError("missing encoded payload length")
    before = root / "before.pavo"
    digest = hashlib.sha256(before.read_bytes()).digest()
    for i, mode in enumerate(("open", "append", "append", "open")):
        path = root / f"ab-{i}.pavo"
        shutil.copyfile(before, path)
        if hashlib.sha256(path.read_bytes()).digest() != digest:
            raise ValueError("inconsistent starting snapshots")
        stats, output, diagnostic = execute([binary, path, docs, mode], root, timeout=300)
        rows.append(dict(stats, operation=mode, bytesAfter=path.stat().st_size))
        if not _counts(stats, exit=0) or output:
            raise ValueError("update control failed: " + diagnostic[:160])
    sources = {r["ioSource"] for r in rows}
    if len(sources) != 1:
        raise ValueError("incomparable I/O counters")
    def difference(field):
        return (rows[1][field] + rows[2][field] - rows[0][field] - rows[3][field]) / 2
    delta = difference("writeBytes")
    return dict(extraWriteBytes=delta, extraFileBytes=difference("bytesAfter"),
                payloadBytes=payload, writeToPayloadRatio=delta / payload,
                source=sources.pop())


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--worker", required=True, type=Path)
    p.add_argument("--report", required=True, type=Path)
    p.add_argument("--documents", type=int, default=1024)
    p.add_argument("--queries", type=int, default=1000)
    p.add_argument("--external-limit-bytes", type=int)
    p.add_argument("--limit-context")
    args = p.parse_args()
    binary = args.worker.resolve(strict=True)
    if not 32 <= args.documents <= 2048 or not 1 <= args.queries <= 10_000:
        p.error("need 32..2048 documents and 1..10000 queries")
    root = Path(__file__).resolve().parents[2]
    report = dict(started=datetime.now(timezone.utc).isoformat(), platform=platform.platform(),
                  revision=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip(),
                  sha256=hashlib.sha256(binary.read_bytes()).hexdigest(), status="failed",
                  planned=args.queries, limit=args.external_limit_bytes, limitContext=args.limit_context)
    with args.report.open("x", encoding="utf-8") as output, tempfile.TemporaryDirectory() as temp:
        metrics, data, diag = execute([binary, Path(temp) / "experiment", args.documents, args.queries],
                                      temp, timeout=1800)
        report["process"] = metrics
        try:
            if not _counts(metrics, exit=0):
                raise ValueError("worker failed: " + diag[:240])
            result = read_object(data)
            validate(result, args.documents, args.queries)
            report["measurement"] = result
            report["controls"] = []
            report["writes"] = measure_writes(binary, Path(temp) / "experiment", args.documents,
                                              result["updatePayloadBytes"], report["controls"])
            report["status"] = "pass"
            print("Recall@10", result["matches"], "/", result["denominator"], result["recall"])
        except (ValueError, TypeError, KeyError, OSError) as e:
            report["error"] = str(e)
            print(e)
        json.dump(report, output, ensure_ascii=False)
    return int(report["status"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
