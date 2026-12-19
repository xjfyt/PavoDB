"""Build a disposable v2 file and compare sparse and full read paths.

Add --large on 64-bit systems with enough temporary storage to exceed 256 MiB.
On macOS, record peak RSS for each CLI process separately via /usr/bin/time.
"""
import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from bench import fingerprint, require

MIB = 1 << 20
QUERY_BYTES = 512 * MIB


def compare_queries(invoke, path, cap, count, body):
    """Check each execution against the fixture, not just against its peer."""
    common = [path, *cap, "--format", "json"]
    scan = ["--disk-query", "--query-bytes", str(QUERY_BYTES)]
    queries = [
        ("diskCount", "fullCount", ["-c", "MATCH (n:V) RETURN count(*) AS total"],
         {"columns": ["total"], "rows": [[count]]}),
        ("diskHop", "fullHop", ["--params", json.dumps({"root": 1}), "-c",
                                "MATCH (a:V {id:$root})-[:E]->(b:V) RETURN b.id AS id"],
         {"columns": ["id"], "rows": [[count], [count]]}),
        ("diskTail", "full", ["--params", json.dumps({"last": count}), "-c",
                              "MATCH (n:V {id:$last}) RETURN n.id AS id, n.body AS body"],
         {"columns": ["id", "body"], "rows": [[count, body]]}),
    ]
    for disk, full, query, expected in queries:
        for name, options in ((disk, scan), (full, ["--read-only"])):
            actual = invoke(name, [*options, *common, *query])
            # Distinguish JSON integers from booleans and floating-point values.
            require(json.dumps(actual, sort_keys=True) == json.dumps([expected], sort_keys=True),
                    f"{name}: unexpected result shape or value")


def exercise(cli, root, large):
    count = 260 if large else 12
    report = {"sha256": fingerprint(cli), "nodes": count, "queryBytes": QUERY_BYTES,
              "observations": {}}
    path = root / "graph.pavo"
    params = root / "params.json"
    params.write_text(json.dumps({"text": "x" * MIB}), encoding="utf-8")
    cap = ["--max-graph-bytes", str((count + 2) * MIB)]

    def invoke(name, args, *, script="", reject=False):
        cmd = [str(cli), *map(str, args)]
        if sys.platform == "darwin":
            cmd = ["/usr/bin/time", "-l", *cmd]
        start = time.monotonic()
        proc = subprocess.run(cmd, input=script.encode(), capture_output=True,
                              timeout=300, cwd=root)
        elapsed = time.monotonic() - start
        text = proc.stderr.decode("utf-8", "replace")
        if reject:
            require(proc.returncode > 0 and "max_graph_bytes" in text,
                    f"{name} did not reject with the capacity error: {text[:200]}")
        else:
            require(proc.returncode == 0, f"{name} failed: {text[:300]}")
        item = {"seconds": elapsed, "exit": proc.returncode}
        peak = re.search(r"(\d+)\s+maximum resident set size", text)
        if peak:
            item["peakRssBytes"] = int(peak.group(1))
        report["observations"][name] = item
        return [json.loads(row) for row in proc.stdout.splitlines()]

    require(shutil.disk_usage(root).free >= (count * 4 + 128) * MIB,
            "insufficient temporary disk space")
    setup = ["CREATE NODE TABLE V(id INT64 PRIMARY KEY, body STRING)"]
    for start in range(1, count + 1, 8):
        end = min(start + 7, count)
        setup.append(f"UNWIND range({start},{end}) AS i CREATE (:V {{id:i,body:$text}})")
    setup.append("CREATE REL TABLE E(FROM V TO V)")
    link = f"MATCH (a:V {{id:1}}), (b:V {{id:{count}}}) CREATE (a)-[:E]->(b)"
    setup.extend([link, link])
    invoke("create", ["--create", path, *cap, "--script", "--atomic", "--params-file", params],
           script=";\n".join(setup))
    if large:
        invoke("defaultLimit", ["--records", "info", path], reject=True)
    info, = invoke("metadata", ["--records", "info", path, *cap])
    require(info["nodes"] == count and info["logicalBytes"] > count * MIB, "size mismatch")
    report["logicalBytes"] = info["logicalBytes"]
    require(info["hasIndexes"] is True and info["edges"] == 2, "missing indexes or edges")
    report["hasIndexes"] = info["hasIndexes"]
    report["edges"] = info["edges"]
    invoke("tightLimit", ["--read-only", path, "-c", "RETURN 1",
                          "--max-graph-bytes", str(info["logicalBytes"] - 1)], reject=True)
    row, = invoke("tail", ["--records", "nodes", path, *cap, "--after", count - 1, "--limit", 1])
    require(row["_id"] == row["id"] == count and row["body"] == "x" * MIB, "tail mismatch")
    compare_queries(invoke, path, cap, count, row["body"])
    require(invoke("recheck", ["--records", "info", path, *cap]) == [info], "metadata changed")
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", required=True, type=Path)
    parser.add_argument("--large", action="store_true")
    options = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        print(json.dumps(exercise(options.cli.resolve(), Path(temp), options.large), indent=2))
