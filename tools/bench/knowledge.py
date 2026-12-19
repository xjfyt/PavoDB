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

from workload_process import execute


def validate(measurement, size, count):
    m = measurement
    if count < 1 or m["seed"] != 42 or m["warmup"] != 5:
        raise ValueError("invalid sample plan")
    if (m["version"], m["sourceDocuments"], m["queries"], m["dimension"], m["distance"],
            m["ef"], m["k"], m["failures"]) != (1, size, count, 16, "cosine", 64, 10, 0):
        raise ValueError("unexpected measurement shape")
    if m["denominator"] != count * 10 or m["scoreMismatches"]:
        raise ValueError("incomplete sample or score disagreement")
    if (len(m["perQueryOverlap"]) != count or sum(m["perQueryOverlap"]) != m["matches"]
            or any(type(x) is not int or x < 0 or x > 10 for x in m["perQueryOverlap"])
            or m["recall"] != m["matches"] / m["denominator"]):
        raise ValueError("invalid recall denominator")
    for op in ("exactNs", "indexedNs"):
        values = sorted(m[op]["raw"])
        if len(values) != count or any(type(x) is not int or x < 0 for x in values) or m[op]["max"] != values[-1]:
            raise ValueError("incomplete samples")
        for p in (50, 95, 99):
            if m[op][f"p{p}"] != values[(count * p + 99) // 100 - 1]:
                raise ValueError("percentile mismatch")
    for label, seq in (("initial", 1), ("final", 2)):
        info = m[label]
        if (info["checkpoint"]["seq"] != seq or info["dimension"] != 16
                or info["documents"] != size - (size + 7) // 8 - 2 * (seq - 1)
                or any(info[k] != seq for k in ("lexical", "vector", "reasoning", "communities"))):
            raise ValueError("coverage does not match committed change")
    if not m["cacheBytes"] or not m["observedStaleWindowNs"] >= m["refreshNs"]:
        raise ValueError("missing index or stale-window measurement")


def measure_writes(binary, root, docs, payload, rows):
    if not isinstance(payload, int) or payload < 1:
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
        if stats["exit"] != 0 or output:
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
            if metrics["exit"] != 0:
                raise ValueError("worker failed: " + diag[:240])
            result = json.loads(data)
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
