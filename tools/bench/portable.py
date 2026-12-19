"""Create, verify and mark closed PavoDB synthetic copies. See PORTABLE.md."""
import argparse
from contextlib import contextmanager
import errno
import json
import os
from pathlib import Path
import platform
import queue
import re
import shutil
import stat
import subprocess
import tempfile
import threading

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
TOTAL = {"columns": ["total"], "rows": [[3]]}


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


@contextmanager
def holder(cli, mode, path):
    """Wait for a real query reply, not a time delay, before testing contention."""
    replies = queue.Queue()
    with subprocess.Popen([str(cli), mode, str(path), "--format", "json", *CAP],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as child:
        worker = threading.Thread(target=lambda: replies.put(child.stdout.readline(4096)),
                                  daemon=True)
        worker.start()
        try:
            child.stdin.write((COUNT + "\n").encode())
            child.stdin.flush()
            try:
                line = replies.get(timeout=TIMEOUT)
            except queue.Empty:
                raise Failure("fail", "lock holder did not reply") from None
            require(line.endswith(b"\n"), "lock holder closed or exceeded reply limit")
            exact(json.loads(line), TOTAL, "lock holder row count")
            require(child.poll() is None, "lock holder exited early")
            yield
            require(child.poll() is None, "lock holder exited during probes")
            child.stdin.close()
            require(child.wait(timeout=TIMEOUT) == 0, "lock holder failed on EOF")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
            worker.join(timeout=5)


def lock_checks(cli, path):
    with holder(cli, "--existing", path):
        for mode in ("--existing", "--read-only"):
            invoke(cli, mode, path, "-c", COUNT, refused=True)
        invoke(cli, "--indexes", "verify", path, refused=True)
    exact(invoke(cli, "--existing", path, "-c", COUNT), [TOTAL], "reopened writer")
    sha = digest(path)
    with holder(cli, "--read-only", path):
        exact(invoke(cli, "--read-only", path, "-c", COUNT), [TOTAL], "shared reader")
        invoke(cli, "--existing", path, "-c", COUNT, refused=True)
        invoke(cli, "--indexes", "rebuild", path, refused=True)
    assert_digest(path, sha)
    return sha


def deny_creation(directory):
    if os.name != "nt":
        directory.chmod(0o555)
        return "chmod"
    # Windows directory READONLY does not prevent creation. Deny only create
    # file/subdirectory on the brand new disposable child, without inheritance.
    command = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
    if command.is_file():
        result = subprocess.run([str(command), str(directory), "/deny", "*S-1-1-0:(WD,AD)"],
                                capture_output=True, timeout=TIMEOUT)
        if result.returncode == 0:
            return "temporaryDirectoryAcl"
    return "aclUnavailable"


def blocked(path, mode):
    try:
        with path.open(mode):
            pass
    except PermissionError:
        return True
    if mode == "xb":
        path.unlink()
    return False


def readonly_checks(cli, path, sha):
    directory = path.parent / "只读"
    directory.mkdir()
    copy = directory / "原件.pavo"
    copy_new(path, copy, sha)
    try:
        copy.chmod(0o444)
        method = deny_creation(directory)
        file_denied = blocked(copy, "r+b")
        create_denied = blocked(directory / "probe", "xb")
        exact(invoke(cli, "--read-only", copy, "-c", COUNT), [TOTAL], "protected file")
        check_rows(cli, copy, None)
        if file_denied:
            invoke(cli, "--existing", copy, "-c", COUNT, refused=True)
        if create_denied:
            new = directory / "不得创建.pavo"
            invoke(cli, "--create", new, refused=True)
            require(not os.path.lexists(new), "failed create left a file")
        assert_digest(copy, sha)
        return {"readOnlyOpen": "PASS", "directoryMethod": method,
                "fileWriteDenied": "PASS" if file_denied else "SKIP: file remains writable",
                "directoryCreateDenied": "PASS" if create_denied else "SKIP: can still create"}
    finally:
        # On Windows the disposable ACL forbids only adding files/directories.
        # Restore READONLY and remove exactly this new child during temp cleanup.
        directory.chmod(0o700)
        copy.chmod(0o600)


def long_path_checks(cli, path, sha):
    directory = path.parent.joinpath(*[str(i) + "a" * 89 for i in range(3)])
    target = directory / "长路径 β.pavo"
    try:
        directory.mkdir(parents=True)
        copy_new(path, target, sha)
    except OSError as error:
        if error.errno != errno.ENAMETOOLONG and getattr(error, "winerror", None) != 206:
            raise
        return {"longPath": "SKIP: host could not prepare long path"}
    exact(invoke(cli, "--read-only", target, "-c", COUNT), [TOTAL], "long path read")
    check_rows(cli, target, None)
    assert_digest(target, sha)
    exact(invoke(cli, "--existing", target, "-c", COUNT), [TOTAL], "long path write open")
    return {"longPath": "PASS", "pathCharacters": len(str(target))}


def filesystem(cli, temp_dir):
    with tempfile.TemporaryDirectory(prefix="pavo-兼容-", dir=temp_dir) as work:
        path = Path(work).absolute() / "初始 α.pavo"
        create(cli, path)
        sha = lock_checks(cli, path)
        renamed = path.with_name("关闭后 β.pavo")
        path.rename(renamed)
        require(not os.path.lexists(path), "old path survived rename")
        verify(cli, renamed, sha)
        report = {"exclusiveWriter": "PASS", "sharedReaders": "PASS", "rename": "PASS"}
        report.update(long_path_checks(cli, renamed, sha))
        report.update(readonly_checks(cli, renamed, sha))
        assert_digest(renamed, sha)
        return report


def arguments(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="operation", required=True)
    for operation in ("create", "verify", "mark", "filesystem"):
        cmd = commands.add_parser(operation, allow_abbrev=False)
        cmd.add_argument("--cli", required=True, type=Path)
        if operation == "filesystem":
            cmd.add_argument("--temp-dir", type=Path)
        else:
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
        if args.operation == "filesystem":
            result = filesystem(cli, args.temp_dir)
            incomplete = any(str(v).startswith("SKIP:") for v in result.values())
        else:
            incomplete = False
            path = args.file.absolute()
            if args.operation == "create":
                result = create(cli, path)
            elif args.operation == "verify":
                result = verify(cli, path, args.sha256, args.marker)
            else:
                result = mark(cli, path, args.sha256, args.output.absolute(), args.marker)
        report.update(result, status="INCOMPLETE" if incomplete else "PASS")
        code = 2 if incomplete else 0
    except (Failure, OSError, ValueError, TypeError, IndexError, KeyError,
            subprocess.SubprocessError) as error:
        report["error"] = str(error)[:500]
        code = 1
    print(json.dumps(report, separators=(",", ":")))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
