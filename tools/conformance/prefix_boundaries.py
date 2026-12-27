"""Probe STARTS WITH precedence and types without changing M23 or M1 counts."""
import argparse
from collections import Counter
from itertools import product
from pathlib import Path
import subprocess
import tempfile

from m23_boundaries import digest, loads, require
from run import BASE, PY, VERSIONS, encoded, fingerprint


def cases():
    # Expected reference results are for the pinned versions. Only the two
    # unparenthesized/outer groups derive their answers from three-valued logic.
    names = {True: "true", False: "false", None: "null"}
    for prefix, op, x in product(names, ("AND", "OR"), names):
        head = "'bay' STARTS WITH " + {True: "'b'", False: "'y'", None: "null"}[prefix]
        tail = f" {op} {names[x]}"
        decisive = op == "OR"
        pair = (prefix, x)
        expected = decisive if decisive in pair else None if None in pair else not decisive
        yield "outer", f"RETURN {head}{tail} AS k", expected, None
        yield "explicit", f"RETURN ({head}){tail} AS k", expected, None
        if prefix is None:
            yield "inner", f"RETURN 'bay' STARTS WITH (null{tail}) AS k", (
                None if expected is None else False), "bind"

    for side in ("left", "right"):
        strings = [("'maple'", "'m'", True), ("'yard'", "'m'", False)] if side == "left" else [
            ("'b'", "'bay'", True), ("'y'", "'bay'", False)]
        for value, other, expected in strings + [
            ("null", "'b'", None), ("true", "'true'", False), ("false", "'false'", False),
            ("17", "'17'", True), ("true", "null", None),
        ]:
            typed = value in ("true", "false", "17")
            for literal in (True, False):
                prefix = "" if literal else f"UNWIND [{value}] AS v "
                arg = value if literal else "v"
                left, right = (arg, other) if side == "left" else (other, arg)
                query = f"{prefix}RETURN {left} STARTS WITH {right} AS k"
                if literal:
                    yield side + "-literal", query, expected, "bind" if typed else None
                else:
                    stage = "execute" if typed and other != "null" else None
                    yield side + "-unwind", query, expected, stage


def decode(engine, data, count):
    replies = [loads(line) for line in data.splitlines()]
    require(len(replies) == count + 2, "reply count")
    results = []
    for i, r in enumerate(replies, 1):
        require(type(r) is dict and type(r.get("id")) is int and r["id"] == i
                and type(r.get("ok")) is bool, "invalid reply envelope")
        if i in (1, len(replies)):
            require(r["ok"] and r.get("columns") == r.get("rows") == [] and r.get("more") is False,
                    "open or close failed")
        elif not r["ok"]:
            require(r.get("stage") in ("execute", "bind", "parse")
                    and type(r.get("error")) is str and r["error"], "unknown rejection")
            results.append(dict(stage=r["stage"]))
        else:
            rows = r.get("rows")
            require(r.get("columns") == ["k"] and r.get("more") is False and type(rows) is list
                    and len(rows) == 1 and type(rows[0]) is list and len(rows[0]) == 1,
                    "expected a single result")
            results.append(dict(value=rows[0][0]))
    if engine in VERSIONS:
        header, version = replies[0], VERSIONS[engine]
        require(header.get("engine") == engine and header.get("version") in (version, "v" + version)
                and header.get("packageVersion") == version, "unexpected native version")
    return results


def summarize(rows):
    counts = Counter()
    changed = []
    for i, row in enumerate(rows, 1):
        reference = encoded(dict(value=row["expected"]))
        stage = row["stage"]
        expected = encoded(dict(stage=stage)) if stage else reference
        if (any(encoded(row[k]) != reference for k in VERSIONS)
                or encoded(row["pavo"]) != expected):
            changed.append(i)
        else:
            counts[stage or "sameValue"] += 1
    return dict(unchanged=counts, changed=changed)


def check(runner):
    rows = [dict(group=g, query=q, expected=v, stage=s) for g, q, v, s in cases()]
    require(len({r["query"] for r in rows}) == len(rows) == 70, "changed input set")
    messages = [dict(op="open", path=":memory:"), *(dict(op="execute", query=r["query"]) for r in rows),
                dict(op="close")]
    payload = "".join(encoded(dict(m, id=i)) + "\n" for i, m in enumerate(messages, 1)).encode()
    sha = fingerprint(runner)
    engines = {k: [PY, "-B", BASE / "reference.py", k] for k in VERSIONS}
    engines["pavo"] = [runner]
    for engine, command in engines.items():
        with tempfile.TemporaryDirectory(prefix="pavo-prefix-") as tmp:
            p = subprocess.run(command, input=payload, capture_output=True, timeout=45, cwd=tmp)
        require(p.returncode == 0 and not p.stderr, f"{engine}: exit {p.returncode} or diagnostic")
        for row, result in zip(rows, decode(engine, p.stdout, len(rows))):
            row[engine] = result
    require(sha == fingerprint(runner), "runner changed")
    return dict(suite="prefix-v1", runnerSha256=sha, inputSha256=digest(messages), versions=VERSIONS,
                driverSha256=fingerprint(BASE / "reference.py"), probeSha256=fingerprint(Path(__file__)),
                summary=summarize(rows), rows=rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--runner", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    args = parser.parse_args()
    try:
        require(not args.report.exists(), "existing report")
        report = check(args.runner.resolve(strict=True))
        with args.report.open("x", encoding="utf-8") as out:
            out.write(encoded(report) + "\n")
    except (OSError, ValueError, subprocess.TimeoutExpired) as e:
        parser.error(str(e))
    print(encoded(report["summary"]))
    return int(bool(report["summary"]["changed"]))


if __name__ == "__main__":
    raise SystemExit(main())
