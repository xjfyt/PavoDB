"""Check 25 alternating supplier ACL changes and a full backup replay."""
import argparse
from datetime import datetime, timezone
from functools import lru_cache
import hashlib
import json
import math
from pathlib import Path
import platform
import re
import struct
import subprocess
import tempfile

from result_json import read_object
from workload_process import execute

SIZES = (128, 1280)
UPDATES, PER_UPDATE, K, PAGE = 25, 8, 10, 4
FINAL = UPDATES + 1
WIDTHS = (16, 64, 256)
DIMENSION = 16
QUERY_SEED = 20_261_226
WINDOW = ("staleNs", "replayNs", "projectNs", "searchNs", "inferNs", "finishNs")
INDEX = ("extractNs", "embeddingsNs", "lexicalNs", "hnswNs", "finalizeNs")
PUBLISH = ("communitiesNs", "publishNs")


def _expect(record, **expected):
    if not isinstance(record, dict):
        raise ValueError("expected a report object")
    for key, value in expected.items():
        if key not in record or type(record[key]) is not type(value) or record[key] != value:
            raise ValueError("missing or incorrect " + key)


def _coverage(snapshot, seq, documents, checkpoint=None):
    _expect(snapshot, documents=documents, dimension=DIMENSION, lexical=seq, vector=seq,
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


def _vectors(seed, count):
    for _ in range(count):
        v = []
        for _ in range(DIMENSION):
            seed = (seed * 1664525 + 1013904223) & 0xffffffff
            v.append(seed / (1 << 31) - 1)
        yield v


def _query_digest():
    """Reconstruct the shared v3 queries independently, in little-endian binary64."""
    digest = hashlib.sha256()
    for vector in _vectors(QUERY_SEED, UPDATES * PER_UPDATE):
        digest.update(struct.pack(f"<{DIMENSION}d", *vector))
    return digest.hexdigest()


@lru_cache(maxsize=len(SIZES))
def _reference_vectors(size):
    return tuple((n, tuple(v), math.hypot(*v))
                 for n, v in enumerate(_vectors(42, size)) if n % 8)


@lru_cache(maxsize=len(SIZES) * UPDATES * PER_UPDATE)
def _reference_order(size, public, q):
    """Cache only seed-derived rankings, never worker data or validation results."""
    # The positive query norm is common to all scores. The synthetic
    # vectors are bounded, so the dot product needs no range rescaling.
    scores = {n: math.fsum(x * y for x, y in zip(q, v)) / length
              for n, v, length in _reference_vectors(size) if public or n != 1}
    return tuple(sorted(scores, key=scores.__getitem__, reverse=True))


def _reference_rankings(size):
    """Yield independent lists on demand, including when comparing several reports."""
    if type(size) is not int or size not in SIZES:
        raise ValueError("invalid reference size")
    for i, q in enumerate(_vectors(QUERY_SEED, UPDATES * PER_UPDATE)):
        public = (i // PER_UPDATE) % 2 == 1
        yield list(_reference_order(size, public, tuple(q)))


def _ns(record, field):
    n = record.get(field) if isinstance(record, dict) else None
    if type(n) is not int or not 0 <= n < 1 << 64:
        raise ValueError("invalid duration " + field)
    return n


def _p95(values):
    return sorted(values)[(len(values) * 95 + 99) // 100 - 1]


def _timed_p95(field, values):
    # A short operation can fit between clock ticks. Keep those samples in
    # the percentile, but an entirely unresolved v3 series has no timing.
    if not any(values):
        raise ValueError("no positive duration for " + field)
    return _p95(values)


def _identities(ids, size, seq):
    if (not isinstance(ids, list) or len(ids) != K
            or not all(type(n) is int and 0 <= n < size and n % 8 and (seq % 2 or n != 1)
                       for n in ids) or len(set(ids)) != K):
        raise ValueError("incomplete, duplicate or out-of-scope suppliers")
    return ids


def _profile(m, size):
    _expect(m, widths=list(WIDTHS), querySeed=QUERY_SEED, querySha256=_query_digest())
    if any(type(n) is not int for n in m["widths"]):
        raise ValueError("invalid search width")
    phases = {key: [] for key in ("commitNs", *WINDOW, *INDEX, *PUBLISH)}
    authoritative = []
    durations = {ef: [] for ef in (*WIDTHS, None)}
    steps = {ef: [] for ef in durations}
    charged = {ef: [] for ef in durations}
    # Both paths normalize a binary64 query and materialize K scored hits.
    # Use only this common floor, not the engine's allocation estimates.
    minimum_items = DIMENSION + K
    minimum_bytes = minimum_items * struct.calcsize("<d")
    matches = dict.fromkeys(WIDTHS, 0)
    reference = _reference_rankings(size)
    for sample in m["samples"]:
        stages = sample.get("stages")
        for key, series in phases.items():
            series.append(_ns(stages, key))
        elapsed = sum(stages[k] for k in WINDOW)
        if not sample["windowNs"] or not elapsed:
            raise ValueError("empty refresh timing window")
        if (elapsed > sample["windowNs"]
                or sum(stages[k] for k in INDEX) > stages["searchNs"]
                or sum(stages[k] for k in PUBLISH) > stages["finishNs"]):
            raise ValueError("inconsistent refresh phase times")
        trials = sample.get("trials")
        if not isinstance(trials, list) or len(trials) != PER_UPDATE:
            raise ValueError("incomplete query profile")
        for i, trial in enumerate(trials):
            authoritative.append(_ns(trial, "authorityNs"))
            expected = _identities(trial.get("expected"), size, sample["seq"])
            ranking = next(reference)
            if expected != ranking[:K]:
                raise ValueError("authority disagrees with independent cosine reference")
            position = {n: rank for rank, n in enumerate(ranking)}
            runs = trial.get("runs")
            if not isinstance(runs, list) or len(runs) != len(durations):
                raise ValueError("incomplete search width series")
            # Rotate exact and indexed executions to check ordering as well
            # as coverage. A missing ef is not the same as an explicit null.
            for j, run in enumerate(runs):
                ef = (*WIDTHS, None)[(i + j) % len(durations)]
                _expect(run, ef=ef)
                durations[ef].append(_ns(run, "ns"))
                for key, series, minimum, maximum in (
                        ("steps", steps, minimum_items, 2_000_000),
                        ("chargedBytes", charged, minimum_bytes, 128 * 1024 * 1024)):
                    value = run.get(key)
                    if type(value) is not int or not minimum <= value <= maximum:
                        raise ValueError("missing or out-of-budget " + key)
                    series[ef].append(value)
                actual = _identities(run.get("ids"), size, sample["seq"])
                if actual != sorted(actual, key=position.__getitem__):
                    raise ValueError("hits are out of cosine order")
                if (ef is None or ef >= sample["documents"]) and actual != expected:
                    raise ValueError("exact or exhaustive search disagrees with authority")
                if ef is not None:
                    count = len(set(expected).intersection(actual))
                    if ef == 64 and sample["overlap"][i] != count:
                        raise ValueError("baseline overlap does not match reported identities")
                    matches[ef] += count
    denominator = UPDATES * PER_UPDATE * K
    return dict(phaseP95Ns={key: _timed_p95(key, series) for key, series in phases.items()},
                authorityP95Ns=_timed_p95("authorityNs", authoritative),
                exactP95Ns=_timed_p95("exact", durations[None]),
                exactStepsP95=_p95(steps[None]), exactChargedBytesP95=_p95(charged[None]),
                widths=[dict(ef=ef, p95Ns=_timed_p95(f"ef={ef}", durations[ef]),
                             stepsP95=_p95(steps[ef]),
                             chargedBytesP95=_p95(charged[ef]), matches=matches[ef],
                             denominator=denominator, recallAt10=matches[ef] / denominator)
                        for ef in WIDTHS])


def summarize(m, suppliers=None, profile=None):
    """Keep legacy v1/v2 windows. Only v3 measures phases and query timing series."""
    _expect(m, seed=42, k=K, ef=64, page=PAGE)
    version = m.get("version")
    if type(version) is not int or version not in (1, 2, 3):
        raise ValueError("unknown report version")
    if profile is not None and (type(profile) is not bool or profile != (version == 3)):
        raise ValueError("measurement mode does not match request")
    if version < 3 and any(k in m for k in ("querySeed", "querySha256", "widths")):
        raise ValueError("unexpected profile fields")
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
        if version < 3 and ("stages" in sample or "trials" in sample):
            raise ValueError("unexpected profile samples")
        windows.append(_ns(sample, "windowNs"))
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
    summary = {"windowP95Ns": _p95(windows), "recoveryNs": m["recoveryNs"],
               "matches": matches, "denominator": denominator, "recallAt10": matches / denominator,
               "filesBytes": m["sourceBytes"] + m["replicaBytes"] + m["restoredBytes"]}
    if version == 3:
        summary.update(_profile(m, size))
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--suppliers", type=int, choices=SIZES, help="supplier count (default 128)")
    parser.add_argument("--profile", action="store_true",
                        help="measure refresh phases and ef=16/64/256 on shared queries")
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
        if args.suppliers is not None or args.profile:
            command.append(size)
        if args.profile:
            command.append("--profile")
            report.update(plannedWidths=WIDTHS, querySeed=QUERY_SEED)
        stats, data, diagnostic = execute(command, temp, timeout=300)
        report["process"] = stats
        try:
            if type(stats.get("exit")) is not int or stats["exit"] != 0:
                raise ValueError("worker failed: " + diagnostic[:300])
            if (type(stats.get("writeBytes")) is not int or stats["writeBytes"] <= 0
                    or not isinstance(stats.get("ioSource"), str) or not stats["ioSource"]):
                raise ValueError("missing process write counters")
            if args.profile and (type(stats.get("peakRssBytes")) is not int or stats["peakRssBytes"] <= 0
                                 or not isinstance(stats.get("rssSource"), str) or not stats["rssSource"]
                                 or type(stats.get("seconds")) not in (float, int)
                                 or not math.isfinite(stats["seconds"]) or stats["seconds"] <= 0):
                raise ValueError("invalid profile process timing or memory counters")
            if hashlib.sha256(binary.read_bytes()).hexdigest() != report["sha256"]:
                raise ValueError("worker changed during measurement")
            report["measurement"] = read_object(data)
            report["summary"] = summarize(report["measurement"], size, args.profile)
            report["status"] = "pass"
            print(report["summary"], "writeBytes", stats["writeBytes"])
        except (ValueError, TypeError, KeyError) as exc:
            report["error"] = str(exc)
            print(exc)
        json.dump(report, out)
    return int(report["status"] != "pass")


if __name__ == "__main__":
    raise SystemExit(main())
