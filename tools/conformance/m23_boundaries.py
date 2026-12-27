"""Recheck a complete temporal + containers M23 report and its 34 known differences."""

import argparse
from collections import Counter
from dataclasses import asdict
from datetime import datetime, timezone
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys

from cases import op, sql
from m23_examples import controls
from run import compare, encoded, fingerprint
import tck


# afc0e15 and f7fc471. Hash the entire ordered cases array, including every
# assertion, skip reason and error. No external corpus or raw logs are bundled.
CASES_SHA256 = "21f842f2c15f360f40632c17714e8eefd7b6434cdab6e1d58e523c85b6599062"
GROUPS = dict(read=13, write=6, comparison=8, temporal=2, depth=2, label=2, prefix=1)
STAGES = dict(read="bind", write="bind", comparison="execute", temporal="execute",
              depth="parse", label="parse", prefix="bind")
CATEGORIES = {"not-adapted": 1712, "pass": 2151, "parse": 4, "bind": 20, "execute": 10}
SAME = {f"{key}->{key}": count for key, count in CATEGORIES.items()}
EXTENDED = {**SAME, "parse->parse": 2, "pass->pass": 2024,
            "not-adapted->pass": 127, "not-adapted->parse": 2}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    obj = {}
    for key, value in pairs:
        require(key not in obj, "duplicate JSON field")
        obj[key] = value
    return obj


def finite(text):
    number = float(text)
    require(math.isfinite(number), "non-finite number")
    return number


def loads(data):
    return json.loads(data.decode("utf-8"), object_pairs_hook=unique,
                      parse_constant=finite, parse_float=finite)


def digest(data):
    return hashlib.sha256(encoded(data).encode()).hexdigest()


def index(rows, key):
    result = {}
    for row in rows:
        k = key(row)
        require(k not in result, "duplicate M23 location")
        result[k] = row
    return result


def location(row):
    return Path(row["feature"]).stem, row["line"], row["exampleLine"]


def validate(report, runner_sha):
    cases = report["cases"]
    require(isinstance(cases, list) and len(cases) == 3897, "incomplete report")
    require(digest(cases) == CASES_SHA256, "M23 cases changed, review the full report")
    require(datetime.fromisoformat(report["utc"]).tzinfo is not None, "missing report time zone")
    expected = dict(format=2, revision=tck.REVISION, corpusSha256=tck.DIGEST,
                    valueProfile="temporal-1", containerProfile="lists-maps-1", feature=None,
                    total=3897, executed=2185, runnerSha256=runner_sha, categories=CATEGORIES,
                    counts={"pass": 2151, "fail": 34, "skip": 1712},
                    skipReasons=Counter(r["reason"] for r in cases if r["status"] == "skip"))
    metadata = {k: v for k, v in report.items() if k not in ("cases", "utc", "baseline")}
    require(encoded(metadata) == encoded(expected), "incorrect source profile, runner or counts")
    if "baseline" in report:
        old = report["baseline"]
        require(set(old) == {"regressions", "transitions", "runnerSha256"}
                and re.fullmatch("[0-9a-f]{64}", old["runnerSha256"])
                and old["regressions"] == []
                and encoded(old["transitions"]) in (encoded(SAME), encoded(EXTENDED)),
                "unexpected baseline summary")
    failed = index((r for r in cases if r["status"] == "fail"), location)
    examples = index(controls(), lambda c: c.key)
    require(failed.keys() == examples.keys()
            and Counter(c.group for c in examples.values()) == GROUPS,
            "incomplete control coverage")
    for key, row in failed.items():
        require(row["stage"] == STAGES[examples[key].group], f"stage changed at {key}")
    return failed, examples


def fixtures(root, records):
    # Rebuild the adapter inputs even for passes and omissions. Only failing
    # cases are retained for live replay. Do not trust an old report alone
    # when a local change could have altered a formerly passing assertion.
    wanted = {}
    pending = index(records, lambda r: (r["feature"], r["line"], r["exampleLine"]))
    for name, source in tck.checkout(root).items():
        for entry, skip, body, args in tck.scenarios(name, source):
            key = entry["feature"], entry["line"], entry["exampleLine"]
            row = pending.pop(key, None)
            require(row is not None and entry["scenario"] == row["scenario"],
                    f"ambiguous or new location {key}")
            try:
                if skip:
                    raise tck.Skip(skip)
                step = tck.statement(body, args, containers=True)
                tck.temporal_expected(entry, step)
            except tck.Skip as exc:
                require(row["status"] == "skip" and str(exc) == row["reason"],
                        f"skip changed at {key}")
                continue
            query_sha = hashlib.sha256(step.request["query"].encode()).hexdigest()
            require(row["status"] != "skip" and query_sha == row["querySha256"]
                    and digest(asdict(step)) == row["fixtureSha256"], f"fixture changed at {key}")
            if row["status"] == "fail":
                wanted[location(row)] = step
    require(not pending, "missing M23 location")
    return wanted


def session(runner, steps):
    opening = op("open")
    opening.request["path"] = ":memory:"
    commands = [opening, *steps, op("close")]
    data = "".join(encoded(dict(s.request, id=i)) + "\n" for i, s in enumerate(commands, 1))
    p = subprocess.run([runner], input=data.encode(), capture_output=True, timeout=10)
    require(not p.returncode and not p.stderr, f"runner exit {p.returncode} or diagnostic")
    replies = [loads(line) for line in p.stdout.splitlines()]
    return commands, replies


def check(commands, replies, first_id=1):
    status, reason = compare(commands, replies, first_id=first_id)
    require(status == "pass", reason[:200])
    active = False
    for step, reply in zip(commands, replies):
        if not reply["ok"]:
            continue
        if step.request["op"] in ("begin", "rollback"):
            active = step.request["op"] == "begin"
        require(reply.get("inTransaction") is active, "wrong transaction state")
        if not step.columns:
            require(not reply["columns"] and not reply["rows"], "unexpected result table")


def observations(runner):
    # Track the last representable civil day separately. A construction
    # succeeding does not imply that every conversion to an instant succeeds.
    first = "localdatetime('9999-12-30T22:00:00')"
    queries = [
        f"duration.{fn}(date('9999-12-{day}'),date('9999-12-{day}'))"
        for fn in ("between", "inMonths") for day in (30, 31)
    ] + [
        f"duration.inSeconds({first},localdatetime('9999-12-30T22:00:{second}'))"
        for second in ("00.999999999", "01")
    ]
    commands, replies = session(runner, [sql("RETURN " + expr + " AS k") for expr in queries])
    # Observe the actual result without treating a particular rejection as
    # required. Validate framing, column names, value types and diagnostics.
    require(len(replies) == len(commands), "incomplete observations")
    check([commands[0]], [replies[0]])
    observed = []
    for i, (expr, row) in enumerate(zip(queries, replies[1:-1]), 2):
        require(type(row["id"]) is int and row["id"] == i, "bad observation id")
        if row["ok"] is True:
            rows = row["rows"]
            require(row["columns"] == ["k"] and row["more"] is False
                    and row["inTransaction"] is False and isinstance(rows, list)
                    and len(rows) == 1 and isinstance(rows[0], list) and len(rows[0]) == 1,
                    "malformed duration result")
            value = rows[0][0]
            require(isinstance(value, dict) and value.get("_pavoTemporal") == "duration"
                    and isinstance(value.get("iso"), str) and value["iso"],
                    "invalid duration")
            observed.append(dict(expression=expr, iso=value["iso"]))
        else:
            require(row["ok"] is False and isinstance(row["error"], str) and row["error"]
                    and isinstance(row["stage"], str) and row["stage"], "missing diagnostic")
            observed.append(dict(expression=expr, stage=row["stage"], error=row["error"]))
    check([commands[-1]], [replies[-1]], first_id=len(commands))
    return observed


def run(source, runner, root):
    sha = fingerprint(runner)
    with source.open("rb") as stream:
        raw = stream.read((8 << 20) + 1)
    require(len(raw) <= (8 << 20), "source report exceeds 8 MiB")
    report = loads(raw)
    failed, examples = validate(report, sha)
    wanted = fixtures(root, report["cases"])
    require(wanted.keys() == failed.keys(), "missing M23 replay")
    records = []
    for key, row in failed.items():
        replay = tck.evaluate(runner, wanted[key])
        expected = {k: row[k] for k in ("status", "reason", "stage", "detail")}
        same = encoded(replay) == encoded(expected)
        control = examples[key]
        result = dict(feature=row["feature"], line=row["line"], exampleLine=row["exampleLine"],
                      scenario=row["scenario"], sourceStage=row["stage"], group=control.group,
                      fixtureSha256=row["fixtureSha256"], replay=replay, unchanged=same,
                      controlSha256=digest(asdict(control)), control="pass")
        try:
            check(*session(runner, control.steps))
        except ValueError as exc:
            result.update(control="difference", reason=str(exc)[:200])
        records.append(result)
    observed = observations(runner)
    require(fingerprint(runner) == sha, "runner changed")
    unchanged = sum(r["unchanged"] for r in records)
    passed = sum(r["control"] == "pass" for r in records)
    matched = unchanged == passed == len(records) == 34
    return dict(format=1, utc=datetime.now(timezone.utc).isoformat(), revision=tck.REVISION,
                sourceSha256=hashlib.sha256(raw).hexdigest(), runnerSha256=sha,
                casesSha256=CASES_SHA256, sourceCounts=report["counts"], sourceTotal=report["total"],
                sourceExecuted=report["executed"], groups=GROUPS,
                sourceSkipReasons=report["skipReasons"], sourceCategories=report["categories"],
                controlQueries=sum(step.request["op"] == "execute" for control in examples.values()
                                   for step in control.steps),
                unchanged=unchanged, controlPassed=passed, cases=records, observed=observed,
                status="matched" if matched else "difference")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("source-report", "runner", "checkout", "report"):
        parser.add_argument("--" + name, type=Path, required=True)
    args = parser.parse_args()
    try:
        require(not args.report.exists(), "report already exists")
        data = run(args.source_report, args.runner.resolve(strict=True), args.checkout)
        with args.report.open("x", encoding="utf-8") as output:
            json.dump(data, output, ensure_ascii=False, allow_nan=False, indent=2)
            output.write("\n")
    except (OSError, ValueError, TypeError, AttributeError, KeyError, IndexError,
            RecursionError, OverflowError, tck.Skip, subprocess.SubprocessError) as exc:
        print("incomplete:", exc, file=sys.stderr)
        return 2
    print(data["status"], "unchanged", data["unchanged"], "controls", data["controlPassed"])
    return int(data["status"] != "matched")


if __name__ == "__main__":
    raise SystemExit(main())
