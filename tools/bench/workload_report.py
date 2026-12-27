"""Recompute the fixture signature, request denominators and nearest-rank quantiles."""
import json
import math

from bench import require

SIZES = {"small": 10_000, "medium": 100_000, "large": 1_000_000}
REQUESTS = {
    "profile": {"hit", "miss", "hot", "sparse", "cancel", "budget", "reuse"},
    "reopen": {"reopen"},
    "read": {"point", "missing", "hubPage", "twoHop", "expectedBudgetError",
             "expectedCancellation"},
    "concurrent": {"pinnedRead", "shortWrite"},
    "point": {"pinnedRead", "shortWrite"},
}
FIRST_ROW = {"point", "twoHop", "hubPage", "pinnedRead", "hit", "hot", "sparse", "cancel", "reuse"}


def signature(scale, distribution):
    nodes = SIZES[scale]
    mask = (1 << 64) - 1

    def endpoint(index):
        x = (42 + index * 0x9e3779b97f4a7c15) & mask
        x = ((x ^ (x >> 30)) * 0xbf58476d1ce4e5b9) & mask
        x = ((x ^ (x >> 27)) * 0x94d049bb133111eb) & mask
        rank = (x ^ (x >> 31)) % (nodes - 102)
        if distribution == "long-tail":
            rank = rank * rank // (nodes - 102)
        return 102 + rank

    return {"generator": "splitmix64-spokes-v1", "seed": 42, "nodes": nodes,
            "edges": nodes * 10, "batchSize": 10_000, "distribution": distribution,
            "isolatedNode": nodes, "hubOutDegree": nodes // 10, "parallelEdges": [1, 2],
            "selfLoop": 102, "firstRandomEdge": [1, endpoint(206)],
            "lastEdge": [endpoint(nodes * 20), endpoint(nodes * 20 + 1)]}


def exact(actual, expected, context):
    require(json.dumps(actual, sort_keys=True) == json.dumps(expected, sort_keys=True),
            f"unexpected {context}")


# The fixed P1 queries return at most 25 rows per page.
P1_FRAME_BYTES = 64 * 1024


def check_session_terminal(kind, frame, expected):
    """A successful terminal must never double as an error or a partial batch."""
    if kind == "info":
        conflicts = {"error", "code", "message", "complete", "columns", "rows", "changed",
                     "encodedBytes", "commitUnknown", "profile"}
        require(not conflicts.intersection(frame), "conflicting info fields")
        # The audited owner also reports timings, sizes and optional counters.
        frame = {k: frame[k] for k in expected if k in frame}
    elif kind == "write":
        size = frame.get("encodedBytes")
        require(type(size) is int and size > 0, "expected a nonempty two-key write")
        expected = dict(expected, encodedBytes=size)
    elif expected["type"] == "error" and "message" in frame:
        require(isinstance(frame["message"], str), "invalid error message")
        expected = dict(expected, message=frame["message"])
    exact(frame, expected, f"{kind} terminal")


def distribution_ns(summary, expected):
    if not expected:
        require(summary is None, "empty population must not report latency")
        return []
    raw = summary["raw"]
    require(isinstance(raw, list) and len(raw) == expected and
            all(type(n) is int and n >= 0 for n in raw), "invalid sample population")
    ordered = sorted(raw)
    for field, rank in (("p50", 50), ("p95", 95), ("p99", 99), ("max", 100)):
        exact(summary[field], ordered[(len(raw) * rank + 99) // 100 - 1], field)
    return raw


def empty_counts(stage, samples):
    count = samples * len(REQUESTS.get(stage, ()))
    return {"planned": count, "reportedAttempts": 0, "successful": 0, "reportedFailures": 0,
            "unreported": count, "notSuccessful": count, "warmupFailures": 0}


def check_counts(stage, result, samples):
    measures = result["measurements"]
    exact(sorted(measures), sorted(REQUESTS[stage]), "operation names")
    counts = empty_counts(stage, samples)
    for op, series in measures.items():
        for name in ("failed", "successful", "warmupFailed"):
            require(type(series[name]) is int and series[name] >= 0, "invalid request count")
        exact(series["attempted"], samples, "attempted requests")
        exact(series["successful"] + series["failed"], samples, "success/failure denominator")
        exact(series["warmup"], 5, "warmup count")
        require(series["warmupFailed"] <= 5, "invalid warmup failures")
        if "warmupNs" in series:
            times = series["warmupNs"]
            require(isinstance(times, list) and len(times) == 5 and times.count(None) == series["warmupFailed"]
                    and all(t is None or (type(t) is int and t >= 0) for t in times),
                    "invalid warmup timings")
        require(bool(series["failureExamples"]) == bool(series["failed"] + series["warmupFailed"]),
                "missing or unexpected failure diagnostics")
        latency = distribution_ns(series["latencyNs"], series["successful"])
        first = distribution_ns(series["firstRowNs"], series["successful"] if op in FIRST_ROW else 0)
        require(all(a <= b for a, b in zip(first, latency)), "first row arrived after completion")
        counts["reportedAttempts"] += samples
        counts["successful"] += series["successful"]
        counts["reportedFailures"] += series["failed"]
        counts["warmupFailures"] += series["warmupFailed"]
    counts["unreported"] = counts["planned"] - counts["reportedAttempts"]
    counts["notSuccessful"] = counts["planned"] - counts["successful"]
    exact(result["failed"], counts["reportedFailures"] + counts["warmupFailures"], "stage failures")
    return counts


def check_point(result, expected, samples, file_size):
    details = result["point"]
    key = expected["isolatedNode"]
    base = key + 1_000_000
    exact(result["writerCopyBytes"], file_size, "point writer private copy")
    exact(details["api"], "PointWriter.set_i64", "point writer")
    exact(details["durability"], "immediate", "point durability")
    exact(details["pinnedCursorVerified"], True, "pinned cursor")
    exact(details["indexesVerifiedAfterClose"], True, "point index audit")
    exact(details["key"], key, "point key")
    exact(details["initialScore"], base, "initial score")
    if result["failed"] == 0:
        exact(details["finalScore"], base + 5 + samples, "final score")
    expected_row = {"_id": key, "_label": "V", "id": key, "score": base}
    exact(details["recordBytes"], len(json.dumps(expected_row, separators=(",", ":"))),
          "point record width")
    for name in ("logicalBytes", "privateBytesBeforeWrites", "privateBytesWhilePinned",
                 "privateBytesAfterClose"):
        require(type(details[name]) is int and details[name] > 0, "invalid point file size")
    require(details["logicalBytes"] <= file_size, "invalid logical bytes")
    for ms in (details["writerOpenAndAuditMs"], details["postIndexVerifyMs"],
               result["transactionWallMs"], result["cleanReopenAndCheckMs"]):
        require(type(ms) in (int, float) and math.isfinite(ms) and ms >= 0, "invalid point timing")


def validate(stage, payload, expected, samples, file_size):
    if stage == "rebuild":
        exact(payload, {"ok": True, "operation": "rebuild"}, "rebuild status")
        return empty_counts(stage, samples)
    exact(payload["input"], expected, "generator input")
    exact(payload["stage"], "legacy-seed" if stage == "seed" else stage, "worker stage")
    if stage == "seed":
        require(payload["hasIndexes"] is False and payload["logicalBytes"] > 0,
                "legacy fixture already indexed or empty")
        return empty_counts(stage, samples)
    exact(payload["requestedSamples"], samples, "sample count")
    result = payload["result"]
    if stage == "prepare":
        exact(result["nodeTransactions"], expected["nodes"] // 10_000, "node batches")
        exact(result["edgeTransactions"], expected["edges"] // 10_000, "edge batches")
        exact(result["durability"], "immediate", "durability")
        require(result["nodesPerSecond"] > 0 and result["edgesPerSecond"] > 0,
                "missing import rates")
    elif stage == "verify":
        require(result["hasIndexes"] is True and 0 < result["logicalBytes"] <= file_size,
                "invalid verification or logical size")
    elif stage == "read":
        exact(result["twoHop"], {"expectedEdgeVisits": 200, "limit": 100, "batch": 1},
              "bounded two-hop workload")
        require(result["queryBudget"]["steps"] <= 10_000, "unexpected query budget")
    elif stage == "concurrent":
        exact(result["writerCopyBytes"], file_size, "private writer copy size")
        if expected["nodes"] == SIZES["small"]:
            require(result["smallShortest"]["targets"] > 0, "missing shortest path check")
    elif stage == "point":
        check_point(result, expected, samples, file_size)
    if stage in REQUESTS:
        return check_counts(stage, result, samples)
    return empty_counts(stage, samples)
