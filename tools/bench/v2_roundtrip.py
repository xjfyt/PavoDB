"""Alternate two PavoDB builds over a fresh v2 file. Never accept a data path."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile
import time
from types import SimpleNamespace

from bench import connect, fingerprint, require

NODES = "MATCH (v:V) RETURN v.id,v.name ORDER BY v.id"
EDGES = "MATCH (a:V)-[r:E]->(b:V) RETURN a.id,b.id,r.rank ORDER BY r.rank"


def check(before, after, cli=None):
    deadline = time.monotonic() + 60

    def process(runner, **flags):
        opts = SimpleNamespace(runner=runner, deadline=deadline, timeout=15)
        return connect(opts, path, **flags)

    def check_indexes(expected):
        if cli is not None:
            digest = fingerprint(path)
            info = subprocess.check_output([cli, "--records", "info", path], timeout=15)
            require(json.loads(info)["hasIndexes"] is expected, "unexpected v2 index status")
            require(fingerprint(path) == digest, "inspection changed the file")

    with tempfile.TemporaryDirectory(prefix="pavo-v2-") as temp:
        path = Path(temp).resolve() / "graph.pavo"
        with process(before) as db:
            db.call("begin")
            db.query("CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING)")
            db.query("CREATE REL TABLE E(FROM V TO V, rank INT64)")
            db.query("CREATE (:V {id:1,name:$name}),(:V {id:2}),(:V {id:3})", name="Pavo")
            db.query("MATCH (a:V {id:1}),(b:V {id:2}) CREATE "
                     "(a)-[:E {rank:1}]->(a),(a)-[:E {rank:2}]->(b),(a)-[:E {rank:3}]->(b)")
            db.call("commit")
            ids = db.query("MATCH (v:V) RETURN id(v) ORDER BY v.id")
            db.call("close")
        check_indexes(False)
        with process(after, existing=True) as db:
            require(db.query(NODES) == [[1, "Pavo"], [2, None], [3, None]], "old nodes")
            require(db.query(EDGES) == [[1, 1, 1], [1, 2, 2], [1, 2, 3]], "old edges")
            db.call("begin")
            db.query("MATCH (v:V {id:1}) DETACH DELETE v")
            db.call("rollback")
            db.call("begin")
            db.query("MATCH (v:V {id:3}) DELETE v")
            db.query("MATCH (v:V {id:1}) SET v.name=$name", name="PavoDB")
            db.query("MATCH (a:V {id:2}),(b:V {id:1}) CREATE (a)-[:E {rank:4}]->(b)")
            db.call("commit")
            db.call("close")
        check_indexes(True)
        digest = fingerprint(path)
        for binary in (before, after):
            with process(binary, existing=True, readOnly=True) as db:
                require(db.query(NODES) == [[1, "PavoDB"], [2, None]], "updated nodes")
                require(db.query(EDGES) == [[1, 1, 1], [1, 2, 2], [1, 2, 3], [2, 1, 4]],
                        "updated edges")
                require(db.query("MATCH (v:V) RETURN id(v) ORDER BY v.id") == ids[:2],
                        "identity changed")
                db.call("close")
            require(fingerprint(path) == digest, "read-only reopen changed the file")

        # Exercise a real old writer on an indexed file. Even a same-length
        # property edit must invalidate the derived tables for the new reader.
        with process(before, existing=True) as db:
            db.query("MATCH (v:V {id:1}) SET v.name=$name", name="PavoYX")
            db.call("close")
        check_indexes(False)
        with process(before, existing=True) as db:
            db.query("MATCH (v:V {id:2}) DETACH DELETE v")
            db.call("close")
        check_indexes(False)
        with process(after, existing=True) as db:
            require(db.query(NODES) == [[1, "PavoYX"]], "legacy update")
            require(db.query(EDGES) == [[1, 1, 1]], "legacy detach")
            db.query("CREATE (:V {id:2})")
            db.call("close")
        check_indexes(True)
        with process(before, existing=True, readOnly=True) as db:
            require(db.query(NODES) == [[1, "PavoYX"], [2, None]], "rebuilt nodes")
            require(db.query(EDGES) == [[1, 1, 1]], "rebuilt edges")
            db.call("close")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "runner"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--cli", type=Path,
                        help="current pavo CLI; requires a pre-index --baseline")
    args = parser.parse_args()
    check(args.baseline.resolve(strict=True), args.runner.resolve(strict=True),
          args.cli.resolve(strict=True) if args.cli else None)
    print("PavoDB v2 round trip passed")
