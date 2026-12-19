"""Independent Cypher checks. No network or Neo4j driver required by default."""
import argparse
from collections import Counter
from dataclasses import asdict
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

from cases import op, sql
import k0_cases
from run import BASE, encoded, fingerprint, replay


DDL = [
    sql("CREATE NODE TABLE PavoProbe(id INT64 PRIMARY KEY, score INT64, team STRING)"),
    sql("CREATE REL TABLE PAVO_LINK(FROM PavoProbe TO PavoProbe)"),
]
SEED = [
    sql("CREATE (:PavoProbe {id:1,team:'a',score:8}),(:PavoProbe {id:2,team:'a',score:5}),"
        "(:PavoProbe {id:3,team:'b',score:5}),(:PavoProbe {id:4,team:'b'})"),
    sql("MATCH (a:PavoProbe {id:1}),(b:PavoProbe {id:2}),(c:PavoProbe {id:3}) "
        "CREATE (a)-[:PAVO_LINK]->(b),(a)-[:PAVO_LINK]->(b),(b)-[:PAVO_LINK]->(c)"),
    sql("MATCH (a:PavoProbe)-[:PAVO_LINK]->(b:PavoProbe) RETURN a.id AS src,b.id AS dst",
        ["src", "dst"], [[1, 2], [1, 2], [2, 3]]),
]
EMPTY = sql("MATCH (n:PavoProbe) RETURN count(*) AS remaining", ["remaining"], [[0]])

# All projected fields are scalar JSON values. Use explicit aliases and
# complete tie-breaks. The path fixture is acyclic and includes parallel edges.
CASES = {
    "null-in": [
        sql("RETURN 4 IN [1,NULL] AS absent, 4 IN [NULL,4] AS present",
            ["absent", "present"], [[None, True]])],
    "null-case": [
        sql("RETURN CASE NULL WHEN NULL THEN 1 ELSE 0 END AS k", ["k"], [[0]])],
    "nullable-property": [
        sql("MATCH (n:PavoProbe) WHERE n.score IS NULL RETURN n.id AS k, "
            "coalesce(n.score,$fallback) AS v", ["k", "v"], [[4, -1]], params={"fallback": -1})],
    "optional-filter": [
        sql("MATCH (a:PavoProbe) OPTIONAL MATCH (a)-[:PAVO_LINK]->(b:PavoProbe) "
            "WHERE b.id=$key RETURN a.id AS src,b.id AS dst ORDER BY src,dst",
            ["src", "dst"], [[1, 2], [1, 2], [2, None], [3, None], [4, None]],
            ordered=True, params={"key": 2})],
    "optional-group": [
        sql("MATCH (a:PavoProbe) OPTIONAL MATCH (a)-[:PAVO_LINK]->(b:PavoProbe) "
            "RETURN a.id AS k,count(*) AS n,count(b.id) AS hits ORDER BY k",
            ["k", "n", "hits"], [[1, 2, 2], [2, 1, 1], [3, 1, 0], [4, 1, 0]], ordered=True)],
    "group-null": [
        sql("MATCH (n:PavoProbe) RETURN n.team AS team,count(n.score) AS present, "
            "sum(n.score) AS total,avg(n.score) AS mean",
            ["team", "present", "total", "mean"], [["a", 2, 13, 6.5], ["b", 1, 5, 5.0]])],
    "empty-aggregate": [
        sql("MATCH (n:PavoProbe {id:90}) RETURN count(*) AS n,avg(n.score) AS mean",
            ["n", "mean"], [[0, None]])],
    "page-null": [
        sql("MATCH (n:PavoProbe) RETURN n.id AS k,n.score AS v "
            "ORDER BY v ASC,k DESC SKIP 1 LIMIT 3",
            ["k", "v"], [[2, 5], [1, 8], [4, None]], ordered=True)],
    "distinct-page": [
        sql("MATCH (n:PavoProbe) RETURN DISTINCT n.score AS v ORDER BY v DESC LIMIT 2",
            ["v"], [[None], [8]], ordered=True)],
    "bounded-path": [
        sql("MATCH p=(a:PavoProbe {id:1})-[:PAVO_LINK*0..2]->(b:PavoProbe) "
            "RETURN b.id AS k,length(p) AS hops",
            ["k", "hops"], [[1, 0], [2, 1], [2, 1], [3, 2], [3, 2]])],
    "reverse-path": [
        sql("MATCH (c:PavoProbe {id:3})<-[:PAVO_LINK*1..2]-(a:PavoProbe) RETURN a.id AS k",
            ["k"], [[2], [1], [1]])],
    "merge-patch": [
        sql("MERGE (n:PavoProbe {id:5}) ON CREATE SET n.team='c',n.score=12 "
            "RETURN n.score AS v", ["v"], [[12]]),
        sql("MERGE (n:PavoProbe {id:5}) ON MATCH SET n += $patch RETURN n.score AS v",
            ["v"], [[17]], params={"patch": {"score": 17}}),
        sql("MATCH (n:PavoProbe {id:5}) RETURN n.team AS team,n.score AS v",
            ["team", "v"], [["c", 17]])],
    "update-remove": [
        sql("MATCH (n:PavoProbe {id:1}) SET n.score=n.score+$delta RETURN n.score AS v",
            ["v"], [[10]], params={"delta": 2}),
        sql("MATCH (n:PavoProbe {id:1}) REMOVE n.score RETURN n.score AS v", ["v"], [[None]]),
        sql("MATCH (n:PavoProbe) WHERE n.score IS NULL RETURN n.id AS k", ["k"], [[1], [4]])],
}


SUITES = {"base": CASES, "language": k0_cases.cases(),
          "containers": k0_cases.cases(k0_cases.CONTAINERS),
          "lists": k0_cases.from_probes(k0_cases.list_probes()),
          "numeric": k0_cases.cases(k0_cases.NUMERIC),
          "ranges": k0_cases.from_probes(k0_cases.RANGES),
          "distinct": k0_cases.from_probes(k0_cases.DISTINCT),
          "aggregates": k0_cases.from_probes(k0_cases.AGGREGATES),
          "clocks": k0_cases.cases(k0_cases.CLOCKS),
          "paths": k0_cases.from_probes(k0_cases.PATHS),
          "subqueries": k0_cases.from_probes(k0_cases.SUBQUERIES),
          "duration": k0_cases.cases(k0_cases.DURATION),
          "differences": k0_cases.cases(k0_cases.DIFFERENCES),
          "temporal": k0_cases.cases(k0_cases.TEMPORAL)}


def candidate_steps(case):
    return [op("open"), *DDL, op("begin"), *SEED, *case, op("rollback"), EMPTY, op("close")]


def local_reference(port, password, suite="base"):
    if not password:
        return dict(status="blocked", reason="missing PAVO_NEO4J_TEST_PASSWORD")
    # Pin the endpoint in the worker. A stalled driver cannot hold the harness forever.
    command = [sys.executable, str(BASE / "neo_local.py"), "--neo4j-local", str(port),
               "--suite", suite]
    try:
        process = subprocess.run(command, input=password, capture_output=True,
                                 encoding="utf-8", timeout=120)
        if not process.returncode:
            report = json.loads(process.stdout)
            if isinstance(report, dict) and report.get("status") in ("complete", "blocked"):
                return report
    except subprocess.TimeoutExpired:
        return dict(status="timeout", reason="local Neo4j driver exceeded 120s")
    except (ValueError, OSError):
        pass
    return dict(status="blocked", reason="local Neo4j worker failed")


def inspect(runner, port, password, suite="base"):
    cases = SUITES[suite]
    inputs = {name: [asdict(step) for step in candidate_steps(case)]
              for name, case in cases.items()}
    result = dict(format=1, suite=suite, utc=datetime.now(timezone.utc).isoformat(),
                  runnerSha256=fingerprint(runner),
                  suiteSha256=hashlib.sha256(encoded(inputs).encode()).hexdigest(),
                  neo4jRequested=port is not None, cases={})
    for name, case in cases.items():
        observed = replay([runner], candidate_steps(case), 20)
        result["cases"][name] = dict(steps=inputs[name], candidate=observed)
    if port is None:
        ref = dict(status="skipped", reason="--neo4j-local not supplied")
    else:
        ref = local_reference(port, password, suite)
    results = ref.pop("cases", {})
    result["neo4j"] = ref
    counts = Counter()
    for name, record in result["cases"].items():
        missing = "skipped" if port is None else "blocked"
        record["reference"] = results.get(name, dict(status=missing))
        a, b = record["candidate"]["status"], record["reference"]["status"]
        if a != "pass":
            state = "candidate-" + a
        elif port is None:
            state = "candidate-only"
        elif b != "pass":
            state = "reference-" + b
        else:
            state = "shared"
        record["status"] = state
        counts[state] += 1
    result["counts"] = dict(counts)
    result["ok"] = (counts["candidate-only"] == len(cases) if port is None
                    else ref["status"] == "complete" and counts["shared"] == len(cases))
    return result


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", type=Path, required=True)
    cli.add_argument("--report", type=Path, required=True)
    cli.add_argument("--suite", choices=SUITES, default="base")
    cli.add_argument("--neo4j-local", action="store_true",
                     help="compare with an isolated empty local Neo4j database named pavotest")
    cli.add_argument("--neo4j-port", type=int)
    args = cli.parse_args()
    if args.neo4j_port is not None and (not args.neo4j_local or not 1 <= args.neo4j_port <= 65535):
        cli.error("--neo4j-port requires --neo4j-local and a port between 1 and 65535")
    port = (args.neo4j_port or 7687) if args.neo4j_local else None
    # Do not pass reference credentials to the candidate subprocess.
    password = os.environ.pop("PAVO_NEO4J_TEST_PASSWORD", None)
    runner = args.runner.resolve(strict=True)
    with args.report.open("x", encoding="utf-8") as output:
        report = inspect(runner, port, password, args.suite)
        json.dump(report, output, ensure_ascii=False, indent=2, allow_nan=False)
    for name, record in report["cases"].items():
        if record["status"] not in ("candidate-only", "shared"):
            print(name, record["status"])
    print("Neo4j:", report["neo4j"]["status"], report["neo4j"].get("reason", ""))
    print("Cases:", report["counts"])
    return int(not report["ok"])


if __name__ == "__main__":
    sys.exit(main())
