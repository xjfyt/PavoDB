"""Create, verify and mark closed PavoDB synthetic copies. See PORTABLE.md."""
import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess

from bench import Failure, fingerprint, require

TIMEOUT = 30
CAP = ("--max-graph-bytes", str(1 << 20))
ROOT = "根节点 α"
LEAF = "終点 / 🪶"
ISOLATE = "独立 e\u0301"
TAG = "回执"
TITLE = '星图 "引号"\n下一行'
SCORE = 9007199254740993
NOTES = ("并行甲", "并行乙", "原点 ↺", "逆向")
BASE = """
CREATE NODE TABLE V(id STRING PRIMARY KEY, title STRING, score INT64, ready BOOLEAN);
CREATE REL TABLE E(FROM V TO V, rank INT64, note STRING);
CREATE (:V {id:$root, title:$title, score:$score, ready:true}),
       (:V {id:$leaf, title:'终点', score:-7, ready:false}),
       (:V {id:$alone, title:'孤点', score:0, ready:true});
MATCH (a:V {id:$root}), (b:V {id:$leaf})
CREATE (a)-[:E {rank:1, note:$first}]->(b), (a)-[:E {rank:2, note:$second}]->(b),
       (a)-[:E {rank:3, note:$loop}]->(a), (b)-[:E {rank:4, note:$reverse}]->(a);
"""
MARK = """
MATCH (v:V {id:$root}) SET v.score=$changed;
CREATE (:V {id:$tag, title:$receipt, score:42, ready:false});
MATCH (m:V {id:$tag}),(a:V {id:$root}) CREATE (m)-[:E {rank:5, note:$receipt}]->(a);
"""
COUNT = "MATCH (n:V) RETURN count(*) AS total"


def params(marker=None):
    data = {"root": ROOT, "leaf": LEAF, "alone": ISOLATE, "tag": TAG, "title": TITLE,
            "score": SCORE, "changed": SCORE + 1, "first": NOTES[0], "second": NOTES[1],
            "loop": NOTES[2], "reverse": NOTES[3], "receipt": "已验收 / " + (marker or "")}
    return "--params", json.dumps(data, ensure_ascii=False)


def exact(value, expected, context):
    # Python equality alone would conflate true with 1 and 1.0.
    require(json.dumps(value, sort_keys=True) == json.dumps(expected, sort_keys=True),
            f"mismatched {context}")


def invoke(cli, *args, script="", refused=False):
    result = subprocess.run([str(cli), *map(str, args), *CAP], input=script.encode("utf-8"),
                            capture_output=True, timeout=TIMEOUT)
    if refused:
        require(result.returncode == 1 and not result.stdout and
                result.stderr.startswith(b"pavo: storage:"), "expected a storage refusal")
        return []
    require(result.returncode == 0, f"CLI exit {result.returncode} "
            f"({result.stderr[:256].decode(errors='replace')})")
    return [json.loads(line) for line in result.stdout.splitlines()]


def digest(path):
    metadata = path.lstat()
    require(stat.S_ISREG(metadata.st_mode) and not path.is_symlink()
            and not getattr(metadata, "st_file_attributes", 0) & getattr(
                stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400),
            "expected a regular closed database, not a link")
    return fingerprint(path)


def assert_digest(path, expected):
    require(re.fullmatch("[0-9a-fA-F]{64}", expected) is not None, "invalid SHA-256")
    require(digest(path) == expected.lower(), "file digest does not match")


def records(marker):
    changed = marker is not None
    nodes = [
        (1, ROOT, TITLE, SCORE + int(changed), True),
        (2, LEAF, "终点", -7, False),
        (3, ISOLATE, "孤点", 0, True),
    ]
    edges = [(4, 1, 2, 1, NOTES[0]), (5, 1, 2, 2, NOTES[1]),
             (6, 1, 1, 3, NOTES[2]), (7, 2, 1, 4, NOTES[3])]
    if changed:
        receipt = "已验收 / " + marker
        nodes.append((8, TAG, receipt, 42, False))
        edges.append((9, 8, 1, 5, receipt))
    return ([{"_id": i, "_label": "V", "id": k, "title": t, "score": s, "ready": r}
             for i, k, t, s, r in nodes],
            [{"_id": i, "_label": "E", "_src": a, "_dst": b, "rank": r, "note": n}
             for i, a, b, r, n in edges])


def check_rows(cli, path, marker):
    nodes, edges = records(marker)
    info, = invoke(cli, "--records", "info", path)
    n = len(nodes)
    expected = {"format": 2, "epoch": 2, "nodes": n, "edges": len(edges),
                "highWaterMark": n + len(edges), "hasIndexes": True,
                "propertyIndexes": [{"table": "V", "field": f, "nonNull": n, "distinct": n}
                                    for f in ("title", "score")]}
    exact({k: info[k] for k in expected}, expected, "v2 counts, watermark or statistics")
    exact(invoke(cli, "--indexes", "verify", path),
          [{"ok": True, "operation": "verify"}], "index verification")
    exact(invoke(cli, "--records", "nodes", path), nodes, "typed node records")
    exact(invoke(cli, "--records", "edges", path), edges, "typed relationship records")
    return info


def queries(marker):
    changed = marker is not None
    receipt = "已验收 / " + (marker or "")
    incoming = [[ROOT], [LEAF]] + ([[TAG]] if changed else [])
    return [
        ("MATCH (v:V {id:$root}) RETURN v.id AS id, v.title AS title, v.score AS score, v.ready AS ready",
         ["id", "title", "score", "ready"], [[ROOT, TITLE, SCORE + int(changed), True]]),
        ("MATCH (v:V) WHERE v.title=$title RETURN v.id AS id", ["id"], [[ROOT]]),
        ("MATCH (v:V) WHERE v.score=$score RETURN v.id AS id", ["id"], [] if changed else [[ROOT]]),
        ("MATCH (v:V) WHERE v.score=$changed RETURN v.id AS id", ["id"], [[ROOT]] if changed else []),
        ("MATCH (v:V {id:$tag}) RETURN v.title AS title", ["title"], [[receipt]] if changed else []),
        ("MATCH (:V {id:$root})-[:E]->(v:V) RETURN v.id AS id", ["id"], [[LEAF], [LEAF], [ROOT]]),
        ("MATCH (:V {id:$root})<-[:E]-(v:V) RETURN v.id AS id", ["id"], incoming),
        ("MATCH (:V {id:$root})-[:E {rank:2}]->(v:V) RETURN v.id AS id", ["id"], [[LEAF]]),
        ("MATCH (:V {id:$root})-[:E]->(:V)-[:E]->(v:V) RETURN v.id AS id LIMIT 10",
         ["id"], [[ROOT], [ROOT], [LEAF], [LEAF], [ROOT]]),
    ]


def check_queries(cli, path, marker):
    cases = queries(marker)
    args = params(marker)
    relation = ("MATCH (a:V)-[r:E]->(b:V) "
                "RETURN a.id AS source,r.rank AS rank,r.note AS note,b.id AS target ORDER BY rank")
    script = ";\n".join([q for q, _, _ in cases] + [relation]) + ";"
    full = invoke(cli, "--read-only", path, "--script", *args, script=script)
    require(len(full) == len(cases) + 1, "unexpected resident result count")
    nodes, edges = records(marker)
    keys = {row["_id"]: row["id"] for row in nodes}
    links = [[keys[r["_src"]], r["rank"], r["note"], keys[r["_dst"]]] for r in edges]
    exact(full[-1], {"columns": ["source", "rank", "note", "target"], "rows": links},
          "directed relationship properties")
    plans = []
    for i, (q, columns, rows) in enumerate(cases):
        expected = {"columns": columns, "rows": rows}
        exact(full[i], expected, f"resident query {i}")
        disk = ("--disk-query", path, *args, "-c", q)
        exact(invoke(cli, *disk), [expected], f"disk query {i}")
        if i in (0, 1, 2, 8):
            plan, = invoke(cli, *disk, "--explain")
            operators = [row[0] for row in plan["rows"]]
            access = "PropertySeek" if i in (1, 2) else "PrimaryKeySeek"
            exact(operators[0], access, "disk access plan")
            if i == 8:
                exact(operators.count("AdjacencySeek"), 2, "two-hop adjacency access")
            plans.append(operators)
    return plans


def check_marker(marker):
    require(marker and marker.strip() and marker.isprintable() and len(marker) <= 80,
            "use a short printable synthetic marker")


def verify(cli, path, sha256, marker=None):
    if marker is not None:
        check_marker(marker)
    assert_digest(path, sha256)
    try:
        info = check_rows(cli, path, marker)
        plans = check_queries(cli, path, marker)
    finally:
        assert_digest(path, sha256)
    return {"sha256": sha256.lower(), "fileBytes": path.stat().st_size,
            "logicalBytes": info["logicalBytes"], "nodes": info["nodes"], "edges": info["edges"],
            "marker": marker, "indexVerified": True, "readOnlyDigestStable": True,
            "plans": plans, "diskChecks": len(queries(marker))}


def create(cli, path):
    require(not os.path.lexists(path), "creation requires a new path")
    invoke(cli, "--create", path, "--script", "--atomic", *params(), script=BASE)
    invoke(cli, "--indexes", "rebuild", path, "--property", "V", "title", "--property", "V", "score")
    return verify(cli, path, digest(path))


def copy_new(source, target, sha256):
    assert_digest(source, sha256)
    with source.open("rb") as src, target.open("xb") as out:
        shutil.copyfileobj(src, out)
        out.flush()
        os.fsync(out.fileno())
    assert_digest(target, sha256)
    assert_digest(source, sha256)


def mark(cli, source, sha256, output, marker):
    check_marker(marker)
    require(not os.path.lexists(output), "output copy must not exist")
    verify(cli, source, sha256)
    try:
        copy_new(source, output, sha256)
        invoke(cli, "--existing", output, "--script", "--atomic", *params(marker), script=MARK)
        updated = digest(output)
        require(updated != sha256.lower(), "marker commit did not change file")
        return dict(verify(cli, output, updated, marker), sourceSha256=sha256.lower())
    finally:
        assert_digest(source, sha256)


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="operation", required=True)
    for operation in ("create", "verify", "mark"):
        cmd = commands.add_parser(operation, allow_abbrev=False)
        cmd.add_argument("--cli", required=True, type=Path)
        cmd.add_argument("--file", required=True, type=Path)
        if operation in ("verify", "mark"):
            cmd.add_argument("--sha256", required=True)
            cmd.add_argument("--marker", required=operation == "mark")
        if operation == "mark":
            cmd.add_argument("--output", required=True, type=Path)
    return parser.parse_args(argv)


def main(argv=None):
    args = arguments(argv)
    report = {"operation": args.operation, "platform": platform.platform(),
              "architecture": platform.machine(), "status": "FAIL"}
    try:
        cli = args.cli.resolve(strict=True)
        require(cli.is_file(), "expected a CLI executable")
        report["cliSha256"] = fingerprint(cli)
        path = args.file.absolute()
        if args.operation == "create":
            result = create(cli, path)
        elif args.operation == "verify":
            result = verify(cli, path, args.sha256, args.marker)
        else:
            result = mark(cli, path, args.sha256, args.output.absolute(), args.marker)
        report.update(result, status="PASS")
        code = 0
    except (Failure, OSError, ValueError, TypeError, IndexError, KeyError,
            subprocess.SubprocessError) as error:
        report["error"] = str(error)[:500]
        code = 1
    print(json.dumps(report, separators=(",", ":")))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
