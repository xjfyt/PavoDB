"""Measure a single writer's RSS while a large synthetic read snapshot is pinned."""
import argparse
import json
from pathlib import Path
import platform
import subprocess
import tempfile
import time

from bench import connect, require


def rss(db):
    # macOS and Linux ps report KiB for a single PID, not the child process tree.
    return int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(db.child.pid)],
                                       text=True, timeout=5)) * 1024


def workload(args):
    with tempfile.TemporaryDirectory(prefix="pavo-write-") as work:
        path = Path(work) / "test.pavo"
        with connect(args, path) as db:
            db.query("CREATE NODE TABLE Doc(id INT64 PRIMARY KEY, body STRING)")
            db.query("UNWIND $ids AS i CREATE (:Doc {id:i,body:$body})",
                     ids=list(range(6000)), body="a" * 4096)
        with connect(args, path) as db:
            verify = "MATCH (n:Doc {id:1234}) RETURN n.body"
            require(db.query(verify) == [["a" * 4096]], "unexpected initial value")
            db.call("begin", readOnly=False)
            before = rss(db)
            start = time.monotonic()
            db.query("MATCH (n:Doc {id:1234}) SET n.body='changed'")
            elapsed = time.monotonic() - start
            after = rss(db)
            require(db.query(verify) == [["changed"]], "writer cannot see the change")
            db.call("rollback")
            require(db.query(verify) == [["a" * 4096]], "rollback lost the original")
            return dict(rows=6000, bytesPerBody=4096, before=before, after=after,
                        delta=after-before, updateMs=1000*elapsed, system=platform.system())


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--runner", required=True, type=Path)
    args = p.parse_args()
    args.runner = str(args.runner.resolve(strict=True))
    args.deadline = time.monotonic() + 180
    args.timeout = 60
    print(json.dumps(workload(args)))
