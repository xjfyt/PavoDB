"""Replay a strictly delimited subset of an external openCypher M23 checkout."""
import argparse
from collections import Counter
from datetime import datetime, timezone
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys

from cases import op, sql
from run import compare, encoded, fingerprint

REVISION = "007895aff5f33097d67b2e48a0a2babd6bd18590"
DIGEST = "86300a5f6b17d814cf2d28304e153f65f2f0f8c9a526cd4551673c176628e37b"
SCENARIO = re.compile(r"  Scenario( Outline)?: \[(\d+)\] .+")
ORDER = {"Then the result should be, in any order:": False,
         "Then the result should be, in order:": True}


class Skip(Exception):
    """The adapter cannot represent this scenario without changing its meaning."""


def checkout(root):
    head = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"],
                                   timeout=15, text=True).strip()
    if head != REVISION:
        raise ValueError("expected openCypher 1.0.0-M23 at " + REVISION)
    directory = root / "tck"
    corpus = {}
    digest = hashlib.sha256()
    for path in sorted((directory / "features").rglob("*.feature"), key=Path.as_posix):
        name = path.relative_to(directory).as_posix()
        data = path.read_bytes().replace(b"\r\n", b"\n")
        digest.update(name.encode() + b"\0" + hashlib.sha256(data).digest())
        corpus[name] = data.decode("utf-8")
    if len(corpus) != 220 or digest.hexdigest() != DIGEST:
        raise ValueError("missing, extra or modified M23 features")
    return corpus


def cells(line):
    if not line.startswith("|") or not line.endswith("|") or "\\" in line:
        raise Skip("table-encoding")
    return [field.strip() for field in line[1:-1].split("|")]


def examples(lines, outline):
    if not outline:
        yield None, {}, lines
        return
    markers = [i for i, (_, line) in enumerate(lines) if line.strip() == "Examples:"]
    if len(markers) != 1:
        raise ValueError("unexpected Examples count")
    i = markers[0]
    table = [(n, line.strip()) for n, line in lines[i+1:]
             if line.strip() and not line.lstrip().startswith("#")]
    if len(table) < 2:
        raise ValueError("empty Examples")
    names = cells(table[0][1])
    if len(set(names)) != len(names) or not all(names):
        raise ValueError("invalid Examples header")
    for number, line in table[1:]:
        values = cells(line)
        if len(names) != len(values):
            raise ValueError("invalid Examples row")
        yield number, dict(zip(names, values)), lines[:i]


def scenarios(name, source):
    lines = list(enumerate(source.split("\n"), 1))
    starts = [i for i, (_, line) in enumerate(lines) if SCENARIO.fullmatch(line)]
    if len(starts) != sum(line.strip().startswith(("Scenario:", "Scenario Outline:"))
                          for _, line in lines):
        raise ValueError("unrecognized scenario header in " + name)
    if not starts:
        return
    prefix = starts[0]
    while prefix > 0 and lines[prefix-1][1].lstrip().startswith("@"):
        prefix -= 1
    header = [line for _, line in lines[:prefix]
              if line.strip() and not line.lstrip().startswith("#")]
    inherited = len(header) != 1 or not header[0].startswith("Feature: ")
    for i, end in zip(starts, starts[1:] + [len(lines)]):
        number, title = lines[i]
        outline, index = SCENARIO.fullmatch(title).groups()
        tagged = lines[i-1][1].lstrip().startswith("@")
        while end > i + 1 and lines[end-1][1].lstrip().startswith("@"):
            end -= 1
        for example, args, body in examples(lines[i+1:end], outline):
            location = dict(feature=name, line=number, scenario=int(index), exampleLine=example)
            skip = "background" if inherited else "tag" if tagged else None
            yield location, skip, [line for _, line in body], args


def substitute(text, args):
    def lookup(match):
        if match[1] not in args:
            raise Skip("unknown-placeholder")
        return args[match[1]]
    return re.sub(r"<([A-Za-z_][A-Za-z_0-9]*)>", lookup, text)


def floating(text):
    # The typed float oracle compares by value, including both signs of zero.
    number = float(text)
    return 0.0 if number == 0 else number


def scalar(text):
    if re.fullmatch(r"'[^'\\]*'", text):
        return text[1:-1]
    if re.fullmatch(r"true|false|null|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?", text):
        value = json.loads(text, parse_float=floating)
        if not isinstance(value, float) or math.isfinite(value):
            return value
    raise Skip("non-scalar-or-escaped-value")


def statement(body, args):
    # Comments and blank lines outside the query are Gherkin trivia.
    # Never drop, split or reinterpret lines inside the doc string.
    marks = [i for i, line in enumerate(body) if line.strip() == '"""']
    if len(marks) != 2:
        raise Skip("query-count-or-setup")
    first, last = marks
    before, after = ([line.strip() for line in lines
                      if line.strip() and not line.lstrip().startswith("#")]
                     for lines in (body[:first], body[last+1:]))
    if (len(before) < 2 or before[0] not in ("Given any graph", "Given an empty graph")
            or before[-1] != "When executing query:"):
        raise Skip("initial-state")
    params = {}
    if len(before) > 2:
        if before[1] != "And parameters are:" or len(before) < 4:
            raise Skip("setup")
        for line in before[2:-1]:
            row = cells(line)
            if len(row) != 2 or not row[0].isidentifier() or row[0] in params:
                raise Skip("parameter-table")
            params[row[0]] = scalar(substitute(row[1], args))
    if not after or after[0] not in ORDER:
        raise Skip("error-or-other-result")
    if len(after) < 3 or after[-1] != "And no side effects":
        raise Skip("side-effects")
    matrix = [[substitute(field, args) for field in cells(line)] for line in after[1:-1]]
    cols = matrix[0]
    if (not all(cols) or len(set(cols)) != len(cols)
            or any(len(row) != len(cols) for row in matrix)):
        raise Skip("result-shape")
    rows = [[scalar(value) for value in row] for row in matrix[1:]]
    indent = body[first].split('"')[0]
    if any(not line.startswith(indent) for line in body[first+1:last]):
        raise Skip("docstring-indent")
    query = "\n".join(line[len(indent):] for line in body[first+1:last])
    if not query or '\\"""' in query:
        raise Skip("docstring-encoding")
    return sql(substitute(query, args), cols, rows, params=params, ordered=ORDER[after[0]])


def evaluate(runner, step):
    # A write-shaped query may legitimately have no effect. Confirm the empty
    # catalogue after commit. PavoDB entities cannot exist outside tables.
    empty = sql("CALL show_tables() RETURN *", ["id", "name", "type", "comment"], [])
    commands = [op("open"), op("begin"), step, op("commit"), empty, op("close")]
    commands[0].request["path"] = ":memory:"
    payload = "".join(encoded(dict(s.request, id=i)) + "\n" for i, s in enumerate(commands, 1))
    try:
        process = subprocess.run([runner], input=payload.encode(), capture_output=True, timeout=10)
        if process.returncode:
            return dict(status="fail", reason="exit", exitCode=process.returncode)
        replies = [json.loads(line, parse_float=floating) for line in process.stdout.splitlines()]
        state, reason = compare(commands, replies)
        if state != "pass":
            stage = None
            if len(replies) == len(commands) and isinstance(replies[2], dict):
                stage = replies[2].get("stage")
            return dict(status="fail", reason=state, stage=stage, detail=reason[:240])
        if any(reply.get("inTransaction") is not expected for reply, expected
               in zip(replies, [False, True, True, False, False, False])):
            return dict(status="fail", reason="transaction-state")
        return dict(status="pass")
    except subprocess.TimeoutExpired:
        return dict(status="fail", reason="timeout")
    except (ValueError, TypeError, RecursionError):
        return dict(status="fail", reason="malformed-response")


def inspect(corpus, runner, feature):
    if feature is not None and feature not in corpus:
        raise ValueError("unknown feature path")
    items = [case for name, source in corpus.items() for case in scenarios(name, source)]
    if len(items) != 3897 or len({(s["feature"], s["line"], s["exampleLine"])
                                  for s, *_ in items}) != 3897:
        raise ValueError("incomplete M23 inventory")
    report = dict(format=1, utc=datetime.now(timezone.utc).isoformat(), revision=REVISION,
                  corpusSha256=DIGEST, runnerSha256=fingerprint(runner), feature=feature,
                  total=len(items), cases=[])
    for entry, skip, body, args in items:
        try:
            if feature is not None and entry["feature"] != feature:
                raise Skip("not-selected")
            if skip:
                raise Skip(skip)
            step = statement(body, args)
            entry["querySha256"] = hashlib.sha256(step.request["query"].encode()).hexdigest()
            entry.update(evaluate(runner, step))
        except Skip as exc:
            entry.update(status="skip", reason=str(exc))
        report["cases"].append(entry)
    if fingerprint(runner) != report["runnerSha256"]:
        raise ValueError("runner changed during replay")
    counts = Counter(case["status"] for case in report["cases"])
    report["counts"] = {key: counts[key] for key in ("pass", "fail", "skip")}
    report["executed"] = counts["pass"] + counts["fail"]
    report["skipReasons"] = Counter(case["reason"] for case in report["cases"]
                                    if case["status"] == "skip")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--feature", help="one exact features/.../*.feature path")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    try:
        if args.report.exists():
            raise ValueError("report already exists")
        report = inspect(checkout(args.checkout), args.runner.resolve(strict=True), args.feature)
        with args.report.open("x", encoding="utf-8") as output:
            json.dump(report, output, ensure_ascii=False, indent=2)
            output.write("\n")
    except (OSError, ValueError, Skip, subprocess.SubprocessError) as exc:
        print(f"TCK unavailable: {exc}", file=sys.stderr)
        return 2
    print(report["counts"], args.report)
    if not report["executed"]:
        return 2
    return int(report["counts"]["fail"] > 0)


if __name__ == "__main__":
    sys.exit(main())
