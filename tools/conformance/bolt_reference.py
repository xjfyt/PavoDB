"""Run fixed probes against one disposable, empty local Neo4j reference."""
import argparse
import importlib.metadata
import json
import re
import sys

from neo_local import NotEmpty, ensure_empty, error_code

DATABASE = "pavotest"
MISSING = "Neo.ClientError.Statement.ParameterMissing"


class Difference(Exception):
    pass


def check(condition, reason):
    if not condition:
        raise Difference(reason)


def guard(tx):
    names = [record.values() for record in tx.run("CALL db.info() YIELD name RETURN name")]
    if names != [[DATABASE]]:
        raise NotEmpty()
    ensure_empty(tx)


def equal(actual, expected):
    # Python equality alone would conflate True, 1 and 1.0.
    if isinstance(expected, bytes):
        return isinstance(actual, (bytes, bytearray)) and actual == expected
    if type(actual) is not type(expected):
        return False
    if isinstance(expected, dict):
        return actual.keys() == expected.keys() and all(
            equal(actual[k], v) for k, v in expected.items())
    if isinstance(expected, list):
        return len(actual) == len(expected) and all(map(equal, actual, expected))
    return actual == expected


def expect(result, keys, rows):
    check(list(result.keys()) == keys, "column mismatch")
    check(equal([record.values() for record in result], rows), "value or type mismatch")
    return result.consume().counters


def audit(session):
    with session.begin_transaction(timeout=10) as tx:
        guard(tx)
        tx.rollback()


def parameters(session):
    payload = {"unicode": "知识图谱🦚", "raw": b"\x00\x80\xff",
               "mixed": [None, True, False, 0, 1.0, -2**63, 2**63 - 1, {"n": [1, 2]}]}
    with session.begin_transaction(timeout=10) as tx:
        guard(tx)
        expect(tx.run("RETURN $p AS v", {"p": payload}), ["v"], [[payload]])
        tx.rollback()


def paged_stream(session):
    with session.begin_transaction(timeout=10) as tx:
        guard(tx)
        result = tx.run("UNWIND $items AS i RETURN i ORDER BY i", {"items": [3, 1, 2, 1]})
        expect(result, ["i"], [[1], [1], [2], [3]])
        tx.rollback()


def create(tx):
    counters = expect(tx.run("CREATE (p:PavoBoltProbe {k: $k}) RETURN p.k AS k", {"k": 7}),
                      ["k"], [[7]])
    check(counters.nodes_created == 1, "create counter")
    expect(tx.run("MATCH (n) RETURN count(*) AS n"), ["n"], [[1]])


def rollback(session):
    with session.begin_transaction(timeout=10) as tx:
        guard(tx)
        create(tx)
        tx.rollback()
    audit(session)


def error_recovery(session):
    with session.begin_transaction(timeout=10) as tx:
        guard(tx)
        create(tx)
        try:
            tx.run("RETURN $missing AS v").consume()
        except Exception as exc:
            if error_code(exc) != MISSING:
                raise
        else:
            raise Difference("missing parameter accepted")
        tx.rollback()
    # Same session, new transaction. The driver may replace the connection.
    audit(session)
    return {"errorCode": MISSING}


def commit_bookmark(session, driver):
    with session.begin_transaction(timeout=10) as tx:
        guard(tx)
        # Delete only the node bound by CREATE in this statement. No MATCH
        # cleanup, even on failures. No committed test nodes are required.
        counters = tx.run("CREATE (p:PavoBoltProbe) DELETE p").consume().counters
        check((counters.nodes_created, counters.nodes_deleted) == (1, 1), "commit counters")
        guard(tx)
        tx.commit()
    bookmarks = session.last_bookmarks()
    check(bool(bookmarks.raw_values), "missing commit bookmark")
    with driver.session(database=DATABASE, bookmarks=bookmarks) as reader:
        audit(reader)
    return {"bookmarkReused": True}


CASES = {
    "parameters": parameters,
    "paged-stream": paged_stream,
    "rollback": rollback,
    "error-recovery": error_recovery,
    "commit-bookmark": commit_bookmark,
}


def exercise(driver, report):
    info = driver.get_server_info()
    if not re.fullmatch(r"Neo4j/\d+[.][0-9A-Za-z.+_-]+", info.agent):
        return dict(report, reason="unknown server version")
    protocol = info.protocol_version
    if not (isinstance(protocol, tuple) and len(protocol) == 2
            and all(type(v) is int and v >= 0 for v in protocol)):
        return dict(report, reason="unknown protocol version")
    report.update(server=info.agent, protocol=".".join(map(str, protocol)))
    for name, probe in CASES.items():
        try:
            with driver.session(database=DATABASE, fetch_size=1) as session:
                details = probe(session, driver) if probe is commit_bookmark else probe(session)
        except NotEmpty:
            reason = "expected isolated empty pavotest"
            report["cases"][name] = dict(status="blocked", reason=reason)
            return dict(report, reason=reason)
        except Difference as exc:
            report["cases"][name] = dict(status="difference", reason=str(exc))
            return dict(report, status="difference")
        except Exception as exc:
            report["cases"][name] = dict(status="blocked", reason=error_code(exc))
            return dict(report, reason=error_code(exc))
        report["cases"][name] = dict(status="pass", **(details or {}))
    return dict(report, status="complete")


def reference(port, password):
    report = dict(status="blocked", database=DATABASE,
                  cases={name: dict(status="not-run") for name in CASES})
    if not password or not 1 <= port <= 65535:
        return dict(report, reason="invalid local configuration")
    try:
        report["driver"] = importlib.metadata.version("neo4j")
        from neo4j import GraphDatabase
    except ImportError:
        return dict(report, reason="install the optional neo4j Python driver")
    try:
        with GraphDatabase.driver(f"bolt://127.0.0.1:{port}", auth=("neo4j", password),
                                  connection_timeout=5, connection_acquisition_timeout=10,
                                  max_connection_pool_size=1) as driver:
            return exercise(driver, report)
    except Exception as exc:
        return dict(report, reason=error_code(exc))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--neo4j-local", required=True, type=int, metavar="PORT")
    args = parser.parse_args()
    print(json.dumps(reference(args.neo4j_local, sys.stdin.buffer.read().decode("utf-8"))))
