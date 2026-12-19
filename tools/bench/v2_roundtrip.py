"""Alternate two PavoDB builds over a fresh v2 file. Never accept a data path."""
import argparse
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace

from bench import connect, fingerprint, require

NODES = "MATCH (v:V) RETURN v.id,v.name ORDER BY v.id"
EDGES = "MATCH (a:V)-[r:E]->(b:V) RETURN a.id,b.id,r.rank ORDER BY r.rank"


def check(before, after):
    deadline = time.monotonic() + 60

    def process(runner, **flags):
        opts = SimpleNamespace(runner=runner, deadline=deadline, timeout=15)
        return connect(opts, path, **flags)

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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "runner"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    check(args.baseline.resolve(strict=True), args.runner.resolve(strict=True))
    print("PavoDB v2 round trip passed")
