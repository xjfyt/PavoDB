"""Replay a strictly delimited subset of an external openCypher M23 checkout."""
import argparse
from collections import Counter
from dataclasses import asdict, dataclass, replace
from datetime import datetime, timezone
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys

from cases import Step, op, sql
from run import compare, encoded, fingerprint

REVISION = "007895aff5f33097d67b2e48a0a2babd6bd18590"
DIGEST = "86300a5f6b17d814cf2d28304e153f65f2f0f8c9a526cd4551673c176628e37b"
SCENARIO = re.compile(r"  Scenario( Outline)?: \[(\d+)\] .+")
ORDER = {"Then the result should be, in any order:": False,
         "Then the result should be, in order:": True}
LIST_BAG = "Then the result should be (ignoring element order for lists):"


@dataclass
class ListBagStep(Step):
    # Include this distinction in the fixture digest. Ordinary Step digests
    # must stay unchanged when running the extended adapter.
    list_order: str = "unordered"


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


class Container:
    """Read literal list/map cells. Never interpret a cell as an expression."""

    token = re.compile(r"'[^'\\]*'|[A-Za-z_][A-Za-z_0-9]*|"
                       r"-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?|[][{}:,]")

    def __init__(self, text):
        self.text, self.position = text, 0

    def take(self):
        while self.position < len(self.text) and self.text[self.position] in " \t":
            self.position += 1
        match = self.token.match(self.text, self.position)
        if not match:
            raise Skip("container-encoding")
        self.position = match.end()
        return match[0]

    def parse(self, token, depth):
        if token not in ("[", "{"):
            return scalar(token)
        if depth >= 64:
            raise Skip("container-depth")
        mapping = token == "{"
        result = {} if mapping else []
        end = "}" if mapping else "]"
        token = self.take()
        if token == end:
            return result
        while True:
            if mapping:
                if not token.isidentifier() or token in result or self.take() != ":":
                    raise Skip("container-key")
                result[token] = self.parse(self.take(), depth + 1)
            else:
                result.append(self.parse(token, depth + 1))
            separator = self.take()
            if separator == end:
                return result
            if separator != ",":
                raise Skip("container-encoding")
            token = self.take()

    @classmethod
    def read(cls, text):
        if not text.startswith(("[", "{")):
            return scalar(text)
        parser = cls(text)
        value = parser.parse(parser.take(), 0)
        if parser.position != len(text):
            raise Skip("container-encoding")
        return value


def statement(body, args, containers=False):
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
    read = Container.read if containers else scalar
    if len(before) > 2:
        if before[1] != "And parameters are:" or len(before) < 4:
            raise Skip("setup")
        for line in before[2:-1]:
            row = cells(line)
            if len(row) != 2 or not row[0].isidentifier() or row[0] in params:
                raise Skip("parameter-table")
            params[row[0]] = read(substitute(row[1], args))
    list_bag = bool(containers and after and after[0] == LIST_BAG)
    if not after or (after[0] not in ORDER and not list_bag):
        raise Skip("error-or-other-result")
    if len(after) < 3 or after[-1] != "And no side effects":
        raise Skip("side-effects")
    matrix = [[substitute(field, args) for field in cells(line)] for line in after[1:-1]]
    cols = matrix[0]
    if (not all(cols) or len(set(cols)) != len(cols)
            or any(len(row) != len(cols) for row in matrix)):
        raise Skip("result-shape")
    rows = [[read(value) for value in row] for row in matrix[1:]]
    indent = body[first].split('"')[0]
    if any(not line.startswith(indent) for line in body[first+1:last]):
        raise Skip("docstring-indent")
    query = "\n".join(line[len(indent):] for line in body[first+1:last])
    if not query or '\\"""' in query:
        raise Skip("docstring-encoding")
    step = sql(substitute(query, args), cols, rows, params=params, ordered=ORDER.get(after[0], False))
    if not list_bag:
        return step
    # The M23 keys() fixtures have a single flat list. Do not infer the
    # intended ordering of nested values or other rows from this wording.
    if (len(rows) != 1 or len(cols) != 1 or not isinstance(rows[0][0], list)
            or any(isinstance(v, (dict, list)) for v in rows[0][0])):
        raise Skip("unordered-list-shape")
    return ListBagStep(**vars(step))


def temporal_expected(entry, step):
    """Map M23's quoted temporal cells to explicit JSON types before execution."""
    feature, i = entry["feature"], entry["scenario"]
    # The pinned revision fixes all scenario identifiers. Only direct temporal
    # results use these tags. toString, component and comparison rows stay scalar.
    instant = ("date", "localtime", "time", "localdatetime", "datetime")
    families = {
        1: ("date", "localdatetime", "datetime", "date", "localtime", "time",
            "localdatetime", "datetime", "datetime", "datetime", "datetime", "duration"),
        2: (*instant, "datetime", "duration"),
        3: ("date", "localtime", "time", *("localdatetime",) * 4, *("datetime",) * 4),
        9: ("date", "datetime", "localdatetime", "localtime", "time"),
        10: ("duration",) * 13,
    }
    match = re.fullmatch(r"features/expressions/temporal/Temporal(\d+)\.feature", feature)
    if match and int(match[1]) in families:
        number = int(match[1])
        if number == 1 and i == 13:
            # This mixed outline supplies its constructor in the input column.
            kind = step.request["query"].split("(", 1)[0].split()[-1]
            if kind not in ("time", "datetime"):
                raise ValueError("unknown temporal example")
        else:
            kinds = families[number]
            if not 1 <= i <= len(kinds):
                raise ValueError("unexpected temporal scenario")
            kind = kinds[i-1]
    elif feature == "features/clauses/with-orderBy/WithOrderBy1.feature" and 11 <= i <= 20:
        kind = instant[(i-11)//2]
    else:
        return
    for row in step.rows:
        for index, value in enumerate(row):
            if match and number == 10 and i == 1 and index > 0:
                # The remaining three columns hold decomposed integer components.
                continue
            if isinstance(value, str):
                row[index] = {"_pavoTemporal": kind, "iso": value}
            elif value is not None:
                raise ValueError("expected temporal string or null")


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
        if isinstance(step, ListBagStep):
            def canonical(rows):
                if (isinstance(rows, (list, tuple)) and len(rows) == 1
                        and isinstance(rows[0], list) and len(rows[0]) == 1
                        and isinstance(rows[0][0], list)):
                    return [[sorted(rows[0][0], key=encoded)]]
                return rows
            commands[2] = replace(step, rows=canonical(step.rows))
            if len(replies) == len(commands) and isinstance(replies[2], dict):
                replies[2]["rows"] = canonical(replies[2].get("rows"))
        state, reason = compare(commands, replies)
        if state != "pass":
            stage = None
            if (len(replies) == len(commands) and isinstance(replies[2], dict)
                    and replies[2].get("ok") is False):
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


def category(entry):
    """Keep engine rejections, bad answers and adapter omissions disjoint."""
    if entry["status"] == "skip":
        return "not-adapted"
    if entry["status"] == "pass":
        return "pass"
    reason = entry.get("reason")
    if reason in ("exit", "timeout"):
        return reason
    stage = entry.get("stage")
    if stage in ("parse", "bind", "execute", "unsupported"):
        return stage
    if stage in ("budget", "cancelled"):
        return "resource"
    if stage in ("constraint", "storage", "transaction"):
        return "execute"
    detail = entry.get("detail")
    if detail in ("step 3 column mismatch", "step 3 row mismatch"):
        return "wrong-result"
    if detail in ("step 5 column mismatch", "step 5 row mismatch"):
        return "side-effects"
    return "protocol"


def compare_baseline(report, previous):
    """Compare exact locations. Never trade a prior attempt for an adapter skip."""
    if previous.get("valueProfile", "scalar") != report.get("valueProfile", "scalar"):
        raise ValueError("value profile does not match baseline")
    if any(previous.get(key) != report[key]
           for key in ("revision", "corpusSha256", "feature", "total")):
        raise ValueError("report inventory does not match baseline")

    def by_location(data):
        records = {(s["feature"], s["line"], s["exampleLine"]): s
                   for s in data["cases"]}
        if len(records) != data["total"] or len(records) != len(data["cases"]):
            raise ValueError("incomplete or duplicate case locations")
        return records

    old, new = by_location(previous), by_location(report)
    if old.keys() != new.keys():
        raise ValueError("case locations do not match baseline")
    transitions = Counter()
    regressions = []
    for key, before in old.items():
        after = new[key]
        if before["status"] != "skip":
            if after["status"] == "skip":
                raise ValueError("previously attempted case skipped: " + str(key))
            if not before.get("querySha256") or before["querySha256"] != after.get("querySha256"):
                raise ValueError("query changed: " + str(key))
            if "fixtureSha256" in before and before["fixtureSha256"] != after.get("fixtureSha256"):
                raise ValueError("parameters or assertion changed: " + str(key))
        transitions[category(before) + "->" + category(after)] += 1
        if before["status"] == "pass" and after["status"] != "pass":
            regressions.append(dict(feature=key[0], line=key[1], exampleLine=key[2]))
    return dict(runnerSha256=previous["runnerSha256"], transitions=transitions,
                regressions=regressions)


def inspect(corpus, runner, feature, temporal=False, containers=False):
    if feature is not None and feature not in corpus:
        raise ValueError("unknown feature path")
    items = [case for name, source in corpus.items() for case in scenarios(name, source)]
    if len(items) != 3897 or len({(s["feature"], s["line"], s["exampleLine"])
                                  for s, *_ in items}) != 3897:
        raise ValueError("incomplete M23 inventory")
    report = dict(format=2, utc=datetime.now(timezone.utc).isoformat(), revision=REVISION,
                  corpusSha256=DIGEST, runnerSha256=fingerprint(runner), feature=feature,
                  valueProfile="temporal-1" if temporal else "scalar", total=len(items), cases=[])
    if containers:
        report["containerProfile"] = "lists-maps-1"
    for entry, skip, body, args in items:
        try:
            if feature is not None and entry["feature"] != feature:
                raise Skip("not-selected")
            if skip:
                raise Skip(skip)
            step = statement(body, args, containers)
            if temporal:
                temporal_expected(entry, step)
            entry["querySha256"] = hashlib.sha256(step.request["query"].encode()).hexdigest()
            entry["fixtureSha256"] = hashlib.sha256(encoded(asdict(step)).encode()).hexdigest()
            entry.update(evaluate(runner, step))
        except Skip as exc:
            entry.update(status="skip", reason=str(exc))
        entry["category"] = category(entry)
        report["cases"].append(entry)
    if fingerprint(runner) != report["runnerSha256"]:
        raise ValueError("runner changed during replay")
    counts = Counter(case["status"] for case in report["cases"])
    report["counts"] = {key: counts[key] for key in ("pass", "fail", "skip")}
    report["executed"] = counts["pass"] + counts["fail"]
    report["categories"] = Counter(case["category"] for case in report["cases"])
    report["skipReasons"] = Counter(case["reason"] for case in report["cases"]
                                    if case["status"] == "skip")
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("--runner", type=Path, required=True)
    parser.add_argument("--feature", help="one exact features/.../*.feature path")
    parser.add_argument("--baseline", type=Path, help="compare against a prior report")
    parser.add_argument("--temporal-values", action="store_true",
                        help="require tagged temporal values instead of untyped ISO text")
    parser.add_argument("--container-values", action="store_true",
                        help="also replay literal list/map cells and explicit flat unordered lists")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    try:
        if args.report.exists():
            raise ValueError("report already exists")
        report = inspect(checkout(args.checkout), args.runner.resolve(strict=True), args.feature,
                         args.temporal_values, args.container_values)
        if args.baseline is not None:
            previous = json.loads(args.baseline.read_text(encoding="utf-8"))
            report["baseline"] = compare_baseline(report, previous)
        with args.report.open("x", encoding="utf-8") as output:
            json.dump(report, output, ensure_ascii=False, indent=2)
            output.write("\n")
    except (OSError, ValueError, KeyError, TypeError, AttributeError, Skip, subprocess.SubprocessError) as exc:
        print(f"TCK unavailable: {exc}", file=sys.stderr)
        return 2
    print(report["counts"], dict(report["categories"]), args.report)
    if not report["executed"]:
        return 2
    return int(report["counts"]["fail"] > 0)


if __name__ == "__main__":
    sys.exit(main())
