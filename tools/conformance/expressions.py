"""Measure exact matches and report dialect gaps separately from the 40 core scenarios."""
import argparse
import json
from pathlib import Path

from cases import op, sql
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


def check(runner, reference):
    rows = {}
    for name, query, expected in PROBES:
        steps = [op("open"), sql(query, ["k"], expected), op("close")]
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
    args = cli.parse_args()
    report = check(args.runner.resolve(strict=True), args.reference)
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(report, out, ensure_ascii=False, indent=2, allow_nan=False)
    for key, result in report["cases"].items():
        for engine in ("candidate", "reference"):
            run = result[engine]
            if run["status"] != "pass":
                print(key, engine, run["status"], run.get("reason", "")[:120])
    print(args.reference, report["shared"], "/", len(PROBES))
    raise SystemExit(int(report["shared"] != len(PROBES)))
