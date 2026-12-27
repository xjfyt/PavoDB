"""Independent, synthetic controls for the 34 M23 boundary locations."""

from dataclasses import dataclass, replace
from typing import Optional

from cases import Step, op, sql


@dataclass(frozen=True)
class Control:
    feature: str
    line: int
    group: str
    steps: tuple
    example: Optional[int] = None

    @property
    def key(self):
        return self.feature, self.line, self.example


def rejected(step, stage, *before):
    # A failed query makes this explicit transaction rollback-only.
    return (op("begin"), *before, replace(step, errors=(stage,)),
            Step({"op": "commit"}, errors=("transaction",)), op("rollback"))


def value(expr, expected):
    return sql("RETURN " + expr + " AS k", ["k"], [[expected]])


def invalid(expr, stage="execute"):
    return rejected(sql("RETURN " + expr + " AS k"), stage)


def graph_controls():
    visit = sql("CREATE NODE TABLE Visit(id INT64 PRIMARY KEY, score INT64)")
    hop = sql("CREATE REL TABLE Hop(FROM Visit TO Visit)")
    empty = sql("CALL show_tables() RETURN *", ["id", "name", "type", "comment"])
    node = "MATCH (a:Visit) "
    optional = "OPTIONAL " + node
    edge = "MATCH ()-[e:Hop]->() "
    # Exercise an entirely empty catalogue, an unrelated table, then the
    # declared empty target. An accepted write before a rejection must not leak.
    ledger = sql("CREATE NODE TABLE Receipt(id INT64 PRIMARY KEY)")
    pending = sql("CREATE (:Receipt {id:3})")
    clean = sql("MATCH (r:Receipt) RETURN count(*) AS k", ["k"], [[0]])

    def check(step, *, relation=False):
        setup = (visit,) if relation else ()
        target = hop if relation else visit
        return (*rejected(step, "bind"), empty, ledger, *setup,
                *rejected(step, "bind", pending), clean, target, step, clean,
                sql(node + "RETURN count(*) AS k", ["k"], [[0]]))

    for feature, line, statement in [
        ("ReturnOrderBy6", 48, node + "RETURN a.id AS k ORDER BY k"),
        ("ReturnOrderBy6", 60, node + "RETURN a.id AS k ORDER BY a.id DESC"),
        ("ReturnSkipLimit2", 105, node + "RETURN a.id AS k LIMIT 0"),
        ("Return6", 314, node + "WITH a.id AS k RETURN k"),
        ("WithOrderBy4", 417, node + "WITH a.id AS k ORDER BY k RETURN k"),
        ("WithOrderBy4", 430, node + "WITH a.id AS k ORDER BY a.id RETURN k"),
        ("With1", 109, optional + "WITH a RETURN a.id AS k"),
        ("With6", 131, node + "WITH a WITH a.id AS k RETURN k"),
        ("With6", 144, node + "WITH a.id AS i RETURN i + 1 AS k"),
        ("Graph3", 128, optional + "RETURN labels(a) AS k"),
        ("Graph9", 65, optional + "RETURN properties(a) AS k"),
    ]:
        rows = [[None]] if statement.startswith("OPTIONAL") else []
        yield Control(feature, line, "read", check(sql(statement, ["k"], rows)))
    grouping = sql(node + "RETURN a.id AS i, a.id + count(*) AS k", ["i", "k"], [])
    yield Control("Return6", 326, "read", check(grouping))
    count = sql(edge + "RETURN count(e) AS k", ["k"], [[0]])
    yield Control("Return6", 116, "read", check(count, relation=True))

    for feature, line, change in [
        ("Delete1", 93, "DELETE a"),
        ("Remove1", 105, "REMOVE a.score"),
        ("Set1", 157, "SET a.score = 7"),
        ("Set4", 107, "SET a = {score:7}"),
        ("Set5", 33, "SET a += {score:7}"),
    ]:
        step = sql(optional + change + " RETURN a.id AS k", ["k"], [[None]])
        yield Control(feature, line, "write", check(step))
    delete = sql("OPTIONAL " + edge + "DELETE e RETURN e AS k", ["k"], [[None]])
    yield Control("Delete2", 83, "write", check(delete, relation=True))

    for feature, line, action, change in [
        ("Set3", 159, "SET", "SET a.score = 9"),
        ("Remove2", 104, "REMOVE", "REMOVE a.score"),
    ]:
        label = sql(node + action + " a:Typical")
        prop = sql(node + change)
        yield Control(feature, line, "label",
                      (*rejected(label, "parse"), *rejected(prop, "bind"), empty,
                       visit, *rejected(label, "parse"), prop))


def comparisons():
    bad, zero = "0e0 / 0e0", "0e0 / 5e0"
    # The arithmetic fails even when the final projection would be boolean.
    for feature, line, first, sign in [
        ("Comparison1", 176, 189, "="), ("Comparison2", 121, 134, "<"),
    ]:
        for i, (rhs, safe_rhs, equal, less) in enumerate([
            ("4", "4", False, True), ("4.5", "4.5", False, True),
            (bad, zero, True, False), ("'oak'", "'oak'", False, None),
        ]):
            steps = (value(zero, 0.0), value("1e308", 1e308), *invalid("1e308 * 10.0"),
                     *invalid(bad), *invalid(f"toString({bad})"), *invalid(f"{bad} {sign} {rhs}"),
                     value(f"{zero} {sign} {safe_rhs}", equal if sign == "=" else less))
            yield Control(feature, line, "comparison", steps, first + i)


def nesting(mapping):
    def wrap(n, leaf):
        for _ in range(n):
            leaf = "{z:" + leaf + "}" if mapping else "[" + leaf + "]"
        return leaf

    def expected(leaf):
        for _ in range(31):
            leaf = {"z": leaf} if mapping else [leaf]
        return leaf

    empty = "{}" if mapping else "[]"
    return (value(wrap(31, "3"), expected(3)), *invalid(wrap(32, "3"), "parse"),
            value(wrap(31, empty), expected({} if mapping else [])),
            *invalid(wrap(32, empty), "parse"))


def tagged(kind, iso):
    return {"_pavoTemporal": kind, "iso": iso}


def duration(expr, iso):
    return value(expr, tagged("duration", iso))


def calendar():
    low, high = "date('0000-01-01')", "date('9999-12-30')"
    return (value("date({year:0,month:1,day:1})", tagged("date", "0000-01-01")),
            value("date({year:9999,month:12,day:31})", tagged("date", "9999-12-31")),
            *invalid("date({year:-1,month:12,day:31})"),
            *invalid("date({year:10000,month:1,day:1})"),
            duration(f"duration.between({low},{high})", "P9999Y11M29D"),
            duration(f"duration.between({high},{low})", "P-9999Y-11M-29D"),
            duration(f"duration.inMonths({low},{high})", "P9999Y11M"),
            duration(f"duration.inMonths({high},{low})", "P-9999Y-11M"))


def instants():
    low = "localdatetime('0000-01-01T00:00:00')"
    high = "localdatetime('9999-12-30T22:00:00')"
    hours = (10_000 * 365 + 2425 - 2) * 24 + 22
    return (value("localdatetime({year:0,month:1,day:1,hour:0})",
                  tagged("localdatetime", "0000-01-01T00:00")),
            value("localdatetime({year:9999,month:12,day:31,hour:23,minute:59,second:59})",
                  tagged("localdatetime", "9999-12-31T23:59:59")),
            *invalid("localdatetime({year:-1,month:12,day:31,hour:23,minute:59,second:59})"),
            *invalid("localdatetime({year:10000,month:1,day:1,hour:0})"),
            duration(f"duration.inSeconds({low},{high})", f"PT{hours}H"),
            duration(f"duration.inSeconds({high},{low})", f"PT-{hours}H"))


def controls():
    yield from graph_controls()
    yield from comparisons()
    yield Control("Literals7", 154, "depth", nesting(False))
    yield Control("Literals8", 198, "depth", nesting(True))
    dynamic = " AS v RETURN 'oak' STARTS WITH v AS k"
    yield Control("Precedence4", 89, "prefix", (
        value("'oak' STARTS WITH null OR true", True),
        *invalid("'oak' STARTS WITH (null OR true)", "bind"),
        *rejected(sql("UNWIND [true]" + dynamic), "execute"),
        sql("UNWIND ['o', 'k']" + dynamic, ["k"], [[True], [False]])))
    yield Control("Temporal10", 252, "temporal", calendar())
    yield Control("Temporal10", 263, "temporal", instants())
