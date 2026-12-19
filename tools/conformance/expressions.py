"""Measure exact matches and report dialect gaps separately from the 40 core scenarios."""
import argparse
import json
from pathlib import Path

from cases import op, sql
from k0_cases import (AGGREGATES, CLOCKS, CONTAINERS, DIFFERENCES, DISTINCT, DURATION, NUMERIC,
                      PATHS, RANGES, SUBQUERIES, TEMPORAL, list_probes, scalar_probes)
from cypher import candidate_steps
from run import BASE, PY, VERSIONS, fingerprint, replay

# No comparison of physical IDs or result order. Explicit aliases keep expressions portable.
PROBES = [
    ("union", "RETURN 1 AS k UNION RETURN 1 AS k", [[1]]),
    ("union-all", "RETURN 1 AS k UNION ALL RETURN 1 AS k", [[1], [1]]),
    ("union-alias", "RETURN 1 AS k UNION RETURN 2 AS x", [[1], [2]]),
    ("union-empty", "UNWIND [1,2] AS n WITH n WHERE n>9 RETURN n AS k UNION RETURN 3 AS k", [[3]]),
    ("union-scope", "UNWIND [1,1,2] AS n RETURN n AS k UNION RETURN 2 AS k", [[1], [2]]),
    ("union-order", "UNWIND [2,1] AS n RETURN n AS k ORDER BY n LIMIT 1 UNION ALL RETURN 3 AS k", [[1], [3]]),
    ("union-null", "RETURN NULL AS k UNION RETURN NULL AS k", [[None]]),
    ("union-large", "RETURN 9007199254740993 AS k UNION RETURN 9007199254740992 AS k",
     [[9007199254740993], [9007199254740992]]),
]
for name, expr, value in [
    ("substr", "substr('abc',1,2)", "ab"),
    ("string-split", "string_split('a,,b',',')", ["a", "b"]),
    ("list-first", "list_extract([1,2,3],1)", 1),
    ("list-last", "list_extract([1,2,3],-1)", 3),
    ("list-reverse", "list_reverse([1,2,3])", [3,2,1]),
    ("round-digits", "round(-1.25,1)", -1.3), ("round-tens", "round(15,-1)", 20.0),
    ("upper", "upper('ab')", "AB"),
    ("range", "range(2,6,2)", [2, 4, 6]), ("negative-step", "range(4,1,-1)", [4, 3, 2, 1]),
    ("reverse", "reverse('甲乙')", "乙甲"), ("trim", "trim(' a ')", "a"),
    ("substring", "substring('abc',1,1)", "b"), ("split", "split('a,,b',',')", ["a", "", "b"]),
    ("replace", "replace('aba','a','c')", "cbc"), ("left", "left('abc',2)", "ab"),
    ("right", "right('abc',2)", "bc"), ("lower", "toLower('TEXT')", "text"),
    ("head", "head([1,2,3])", 1), ("tail", "tail([1,2,3])", [2, 3]),
    ("last", "last([1,2,3])", 3), ("empty", "isEmpty('')", True),
    ("integer", "toInteger('42')", 42), ("float", "toFloat('1.5')", 1.5),
    ("boolean", "toBoolean('true')", True), ("abs", "abs(-9)", 9),
    ("sign", "sign(-9)", -1), ("sqrt", "sqrt(9.0)", 3.0),
    ("floor", "floor(1.75)", 1.0), ("ceil", "ceil(1.25)", 2.0),
    ("round", "round(-1.5)", -1.0), ("null", "coalesce(NULL,'x')", "x"),
]:
    PROBES.append((name, "RETURN " + expr + " AS k", [[value]]))


CONDITIONAL = [
    ("simple", "RETURN CASE 2 WHEN 1 THEN 'a' WHEN 2 THEN 'b' ELSE 'c' END AS k", [["b"]]),
    ("searched", "RETURN CASE WHEN 1>2 THEN 0 WHEN 1<2 THEN 1 ELSE 2 END AS k", [[1]]),
    ("fallback", "RETURN CASE 3 WHEN 2 THEN 1 END AS k", [[None]]),
    ("nested", "RETURN CASE WHEN true THEN CASE 3 WHEN 3 THEN 7 END ELSE 8 END AS k", [[7]]),
    ("simple-null", "RETURN CASE NULL WHEN NULL THEN 1 ELSE 0 END AS k", [[0]]),
    ("sum", "UNWIND [1,2,3] AS i RETURN sum(CASE WHEN i>1 THEN i ELSE 0 END) AS k", [[5]]),
    ("in", "UNWIND [1,2,3,2] AS i WITH i WHERE i IN [2,3,3] RETURN i AS k", [[2],[2],[3]]),
    ("in-null", "RETURN 2 IN [1,NULL] AS k", [[None]]),
    ("in-match", "RETURN 2 IN [NULL,2] AS k", [[True]]),
    ("large", "RETURN CASE 9007199254740993 WHEN 9007199254740992 THEN 1 ELSE 0 END AS k", [[0]]),
]


def check(runner, reference, probes=PROBES, *, graph=False):
    rows = {}
    for name, query, expected in probes:
        statement = sql(query, ["k"], expected)
        steps = candidate_steps([statement]) if graph else [op("open"), statement, op("close")]
        candidate = replay([runner], steps, 20)
        baseline = replay([PY, str(BASE / "reference.py"), reference], steps, 20, reference=True)
        rows[name] = dict(query=query, expected=expected, candidate=candidate, reference=baseline)
    shared = [k for k, r in rows.items() if r["candidate"]["status"] == r["reference"]["status"] == "pass"]
    return dict(reference=reference, version=VERSIONS[reference], sha256=fingerprint(runner),
                shared=len(shared), cases=rows)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--runner", type=Path, required=True)
    cli.add_argument("--reference", choices=VERSIONS, required=True)
    cli.add_argument("--report", type=Path, required=True)
    suites = {"functions": PROBES, "conditional": CONDITIONAL, "language": scalar_probes(),
              "containers": scalar_probes(CONTAINERS),
              "lists": list_probes(),
              "numeric": scalar_probes(NUMERIC),
              "ranges": RANGES,
              "distinct": DISTINCT,
              "aggregates": AGGREGATES,
              "clocks": scalar_probes(CLOCKS),
              "paths": PATHS,
              "subqueries": SUBQUERIES,
              "duration": scalar_probes(DURATION),
              "differences": scalar_probes(DIFFERENCES),
              "temporal": scalar_probes(TEMPORAL)}
    cli.add_argument("--suite", choices=suites, default="functions")
    args = cli.parse_args()
    probes = suites[args.suite]
    report = check(args.runner.resolve(strict=True), args.reference, probes,
                   graph=args.suite in ("paths", "subqueries"))
    report['suite'] = args.suite
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(report, out, ensure_ascii=False, indent=2, allow_nan=False)
    for key, result in report["cases"].items():
        for engine in ("candidate", "reference"):
            run = result[engine]
            if run["status"] != "pass":
                print(key, engine, run["status"], run.get("reason", "")[:120])
    print(args.reference, report["shared"], "/", len(probes))
    raise SystemExit(int(report["shared"] != len(probes)))
