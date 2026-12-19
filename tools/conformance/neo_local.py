"""Optional local Neo4j reference worker. Only executes built-in fixtures."""
import argparse
import importlib.metadata
import json
import re
import sys

from cypher import EMPTY, SEED, SUITES
from run import compare


class NotEmpty(Exception):
    pass


def ensure_empty(tx):
    # Never project data from another run. Do not delete or reset anything.
    rows = [r.values() for r in tx.run("MATCH (n) RETURN count(*) AS n")]
    if rows != [[0]]:
        raise NotEmpty()


def statement(tx, step, i):
    query = step.request["query"]
    result = tx.run(query, step.request.get("params", {}))
    columns = list(result.keys())
    rows = [record.values() for record in result]
    return dict(id=i, ok=True, columns=columns, rows=rows, more=False)


def exercise(session, case):
    replies = []
    steps = [*SEED, *case, EMPTY]
    tx = session.begin_transaction(timeout=10)
    try:
        ensure_empty(tx)
        for i, step in enumerate(steps[:-1], 1):
            replies.append(statement(tx, step, i))
    finally:
        tx.rollback()
    # Recheck with a separate transaction in the same session.
    tx = session.begin_transaction(timeout=10)
    try:
        replies.append(statement(tx, EMPTY, len(steps)))
    finally:
        tx.rollback()
    status, reason = compare(steps, replies)
    return dict(status=status, reason=reason, replies=replies)


def error_code(exc):
    # Never return driver exception messages, addresses, credentials or query text.
    code = getattr(exc, "code", "")
    if isinstance(code, str) and re.fullmatch(r"Neo\.[A-Za-z0-9.]{1,100}", code):
        return code
    return type(exc).__name__


def reference(port, password, suite="base"):
    report = dict(status="blocked", database="pavotest", cases={})
    if not password or not 1 <= port <= 65535:
        return dict(report, reason="invalid local configuration")
    try:
        report["driver"] = importlib.metadata.version("neo4j")
        from neo4j import GraphDatabase
        from neo4j.exceptions import ClientError
    except ImportError:
        return dict(report, reason="install the optional neo4j Python driver")
    uri = f"bolt://127.0.0.1:{port}"
    try:
        with GraphDatabase.driver(uri, auth=("neo4j", password), connection_timeout=5,
                                  connection_acquisition_timeout=10) as driver:
            info = driver.get_server_info()
            report["server"] = info.agent
            report["protocol"] = str(info.protocol_version)
            if not re.fullmatch(r"Neo4j/\d+[.][0-9A-Za-z.+_-]+", info.agent):
                return dict(report, reason="unknown server version", server=None)
            for name, case in SUITES[suite].items():
                try:
                    with driver.session(database=report["database"]) as session:
                        report["cases"][name] = exercise(session, case)
                except ClientError as exc:
                    if not error_code(exc).startswith("Neo.ClientError.Statement."):
                        raise
                    report["cases"][name] = dict(status="difference", reason=error_code(exc))
    except NotEmpty:
        return dict(report, reason="pavotest must be empty")
    except Exception as exc:
        return dict(report, reason=error_code(exc))
    return dict(report, status="complete")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--neo4j-local", type=int, required=True, metavar="PORT")
    parser.add_argument("--suite", choices=SUITES, default="base")
    args = parser.parse_args()
    result = reference(args.neo4j_local, sys.stdin.buffer.read().decode("utf-8"), args.suite)
    print(json.dumps(result, ensure_ascii=True, allow_nan=False))


if __name__ == "__main__":
    main()
