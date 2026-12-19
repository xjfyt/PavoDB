"""C31–C35。用给定原版和候选进程创建独立测试库，跨进程复核往返。"""

import argparse
import json
from pathlib import Path
import sys
import tempfile

from bundle import Bundle, file_hash, part_path, require
from migrate import connect, export, restore


BIG = 9007199254740993
TEXT = "中文 '音符'\n🦚"


def create_source(runner, path):
    with connect(runner, path) as db:
        db.execute("CREATE NODE TABLE V(id INT64, note STRING, PRIMARY KEY(id))")
        db.execute("CREATE NODE TABLE W(id INT64, active BOOL, weight DOUBLE, PRIMARY KEY(id))")
        db.execute("CREATE REL TABLE E(FROM V TO W, FROM V TO V, tag STRING)")
        db.execute("CREATE (:V {id:1, note:NULL})")
        db.execute("CREATE (:V {id:$n, note:$text})", n=BIG, text=TEXT)
        db.execute("CREATE (:W {id:1, active:true, weight:1.25})")
        for label in ("V", "W", "W"):
            db.execute(f"MATCH (a:V),(b:{label}) WHERE a.id=$n AND b.id=1 "
                       "CREATE (a)-[:E {tag:'same'}]->(b)", n=BIG)
        return db.info.get("version", "unknown")


def check_nodes(runner, path):
    with connect(runner, path) as db:
        rows = sorted(db.scan("MATCH (a:V) RETURN a.id, a.note"))
        require(rows == [[1, None], [BIG, TEXT]], "wrong node values")
        extra = list(db.scan("MATCH (w:W) RETURN w.active, w.weight"))
        require(extra == [[True, 1.25]] and extra[0][0] is True, "wrong bool/double values")


def check_edges(runner, path):
    with connect(runner, path) as db:
        for label, copies in (("V", 1), ("W", 2)):
            rows = list(db.scan(f"MATCH (a:V)-[e:E]->(b:{label}) RETURN a.id,b.id,e.tag"))
            require(rows == [[BIG, 1, "same"]] * copies, f"wrong edge counts V -> {label}")


def exercise(root, source_runner, runner, results):
    source, bundle = root / "source", root / "out"
    version = create_source(source_runner, source)
    check_nodes(source_runner, source)
    check_edges(source_runner, source)
    before = file_hash(source)
    saved = export(source_runner, source, bundle, version, 1)
    snapshot = Bundle(bundle, saved)
    work = root / "pavo"
    migrated = restore(runner, snapshot, work)
    check_edges(runner, migrated)
    results["C32"] = True
    # 已提交的最后一个分片丢失外部确认时，恢复不应再次插边。
    restore(runner, snapshot, work, resume=True)
    check_nodes(runner, migrated)
    check_edges(runner, migrated)
    reverse = root / "return"
    saved_reverse = export(runner, migrated, reverse, "candidate", 2)
    final = restore(source_runner, Bundle(reverse, saved_reverse), root / "reference")
    check_nodes(source_runner, final)
    results["C31"] = True
    check_edges(source_runner, final)
    results["C33"] = True
    with part_path(bundle, len(snapshot.shards) - 1).open("ab") as fp:
        fp.write(b"[]\n")
    failed = root / "broken"
    try:
        restore(runner, Bundle(bundle, saved), failed)
    except ValueError as error:
        require("damaged shard" in str(error) and not failed.exists(), "wrong rejection")
        results["C34"] = True
    else:
        raise AssertionError("corruption not detected")
    require(file_hash(source) == before, "source file changed")
    results["C35"] = True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-runner", required=True)
    parser.add_argument("--runner", required=True)
    args = parser.parse_args()
    results = {f"C{i}": False for i in range(31, 36)}
    try:
        with tempfile.TemporaryDirectory() as work:
            exercise(Path(work), args.source_runner, args.runner, results)
    except Exception as error:
        print(f"{type(error).__name__}: {error}", file=sys.stderr)
    print(json.dumps(results))
    return 0 if all(results.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
