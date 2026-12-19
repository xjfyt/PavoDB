"""Exercise the official driver against a new, loopback-only PavoDB process."""
import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import importlib.metadata
import json
import logging
from pathlib import Path
import platform
import sys
import tempfile
import time

from bolt_reference import DATABASE, MISSING, Difference, check, expect
from neo_local import error_code
from run import ROOT, fingerprint

sys.path.insert(0, str(ROOT / "crates/pavodb-server/tests"))
from bolt_smoke import Fixture, user

DRIVER = "6.0.3"
CASES = (
    "handshake", "bad-auth", "typed-parameters", "unsupported-types",
    "paged-stream", "commit-discard", "rollback", "error-recovery",
    "multiplex", "read-mode", "bookmarks", "database", "budgets",
    "writer-timeout", "pool-switch", "projection", "procedures",
    "algorithms", "retrieval", "proofs", "stale-page", "revocation", "reopen",
)
OPTIONAL = ("algorithms", "retrieval", "proofs")
FORBIDDEN = "Neo.ClientError.Security.Forbidden"
UNAUTHORIZED = "Neo.ClientError.Security.Unauthorized"
COUNT = "MATCH (v:V) RETURN count(*) AS n"


def credentials(account):
    return account["principal"], account["token"]


def driver(addr, account):
    from neo4j import GraphDatabase
    host, port = addr
    check(host == "127.0.0.1" and 0 < port < 65536, "invalid loopback endpoint")
    return GraphDatabase.driver(
        f"bolt://{host}:{port}", auth=credentials(account), connection_timeout=5,
        connection_acquisition_timeout=10, max_connection_pool_size=1,
        max_transaction_retry_time=0,
    )


@contextmanager
def rejected(*expected):
    try:
        yield
    except Exception as exc:
        if error_code(exc) not in expected:
            raise
    else:
        raise Difference("operation was not rejected")


def session(d, **options):
    return d.session(database=DATABASE, fetch_size=1, **options)


def count(s, expected):
    expect(s.run(COUNT), ["n"], [[expected]])


def seed(s):
    with s.begin_transaction() as tx:
        for query in (
            "CREATE NODE TABLE V(id INT64 PRIMARY KEY, name STRING, secret STRING, team STRING)",
            "CREATE NODE TABLE Hidden(id INT64 PRIMARY KEY)",
            "CREATE REL TABLE E(FROM V TO V, ok BOOLEAN, evidence STRING)",
            "CREATE (:Hidden {id:10})",
        ):
            tx.run(query).consume()
        tx.commit()
    result = s.run(
        "UNWIND [1,2,3,4] AS i CREATE (v:V {id:i}) RETURN v.id AS id ORDER BY v.id")
    check(result.fetch(1)[0].values() == [1], "first write record")
    result.consume()  # DISCARD remaining rows still commits on success.
    count(s, 4)
    with s.begin_transaction() as tx:
        tx.run("MATCH (v:V) SET v.team='A', v.name='public', v.secret='classified'").consume()
        tx.run("MATCH (v:V {id:2}) SET v.team='B', v.name='classified'").consume()
        tx.run(
            "MATCH (a:V {id:1}), (b:V {id:2}), (c:V {id:3}), (d:V {id:4}) "
            "CREATE (a)-[:E {ok:true,evidence:'first'}]->(c),"
            "(c)-[:E {ok:true,evidence:'last'}]->(d),"
            "(a)-[:E {ok:false,evidence:'classified'}]->(d),"
            "(a)-[:E {ok:true,evidence:'classified'}]->(b),"
            "(b)-[:E {ok:true,evidence:'classified'}]->(d)").consume()
        tx.commit()


class Suite:
    def __init__(self, report, analytics):
        self.report, self.analytics = report, analytics
        self.cases = report["cases"] = {name: "not-run" for name in CASES}
        self.owner = user("writer", "write")
        self.tenant = user(
            "reader", "projected", scope=[
                dict(table="V", fields=["id", "name"], equals=[dict(field="team", value="A")]),
                dict(table="E", fields=["evidence"], equals=[dict(field="ok", value=True)]),
            ])
        self.tenant["procedures"] = ["pavo.stats", "pavo.procedures", "pavo.tables"]
        if analytics:
            self.tenant["procedures"] += ["algo.degree", "rag.context", "ontology.infer"]
        self.limited = user("limited", "write", maxSteps=512, maxOutput=128)

    @contextmanager
    def case(self, name):
        check(self.cases.get(name) == "not-run", "unexpected or duplicated test")
        self.cases[name] = "fail"
        yield
        self.cases[name] = "pass"

    def transactions(self, addr, d):
        from neo4j import Bookmarks, READ_ACCESS
        with self.case("handshake"):
            info = d.get_server_info()
            check(info.agent.startswith("PavoDB/"), "unexpected server agent")
            check(tuple(info.protocol_version) == (5, 4), "unexpected negotiated version")
            self.report.update(server=info.agent, protocol="5.4")
        with self.case("bad-auth"), driver(addr, user("writer", "write")) as other:
            with rejected(UNAUTHORIZED):
                other.verify_connectivity()
        with session(d) as s:
            with self.case("typed-parameters"):
                payload = {"unicode": "知识图谱🦚", "chunked": "x" * 70000,
                           "mixed": [None, True, False, 0, 1.0, -2**63, 2**63 - 1, {"n": [1, 2]}]}
                expect(s.run("RETURN $p AS v", {"p": payload}), ["v"], [[payload]])
            with self.case("unsupported-types"):
                for value in (b"\x00\x80\xff", float("inf")):
                    with rejected("Neo.ClientError.Statement.TypeError"):
                        s.run("RETURN $x AS x", {"x": value}).consume()
                    expect(s.run("RETURN 7 AS k"), ["k"], [[7]])
            with self.case("paged-stream"):
                expect(s.run("UNWIND $items AS i RETURN i ORDER BY i", items=[3, 1, 2, 1]),
                       ["i"], [[1], [1], [2], [3]])
            with self.case("commit-discard"):
                seed(s)
            with self.case("rollback"):
                with s.begin_transaction() as tx:
                    tx.run("CREATE (:V {id:5})").consume()
                    count(tx, 5)
                    tx.rollback()
                count(s, 4)
            with self.case("error-recovery"):
                for q, code in (("RETURN $omitted AS m", MISSING),
                                ("CREATE (:V {id:1})",
                                 "Neo.ClientError.Schema.ConstraintValidationFailed")):
                    with s.begin_transaction() as tx:
                        tx.run("CREATE (:V {id:6})").consume()
                        with rejected(code):
                            tx.run(q).consume()
                        tx.rollback()
                    count(s, 4)
            with self.case("multiplex"), s.begin_transaction() as tx:
                first = tx.run("UNWIND [1,2,3] AS i RETURN i")
                second = tx.run("UNWIND [4,5] AS j RETURN j")
                expect(first, ["i"], [[1], [2], [3]])
                expect(second, ["j"], [[4], [5]])
                tx.commit()
            with self.case("bookmarks"):
                check(not s.last_bookmarks().raw_values, "unexpected bookmark")
                bookmarks = Bookmarks.from_raw_values({"not-a-pavo-bookmark"})
                with session(d, bookmarks=bookmarks) as other:
                    with rejected("Neo.ClientError.Transaction.InvalidBookmark"):
                        other.run("RETURN 1").consume()
        with self.case("read-mode"), session(d, default_access_mode=READ_ACCESS) as s:
            with rejected(FORBIDDEN):
                s.run("CREATE (:V {id:7})").consume()
            count(s, 4)
        with self.case("database"), d.session(database="other") as s:
            with rejected(FORBIDDEN):
                s.run(COUNT).consume()
        with self.case("budgets"), driver(addr, self.limited) as other, session(other) as s:
            with rejected("Neo.ClientError.Request.Invalid"):
                s.run("CREATE (:V {id:7}) RETURN $payload AS p", payload="x" * 1000).consume()
            with rejected("Neo.ClientError.Request.Invalid"):
                s.run("UNWIND range(1,5000) AS i RETURN count(*)").consume()
            count(s, 4)
        with self.case("writer-timeout"), session(d) as s, driver(addr, self.owner) as other:
            with s.begin_transaction(timeout=0.4) as tx:
                tx.run("CREATE (:V {id:8})").consume()
                time.sleep(0.6)
                with session(other) as competitor, competitor.begin_transaction() as t:
                    count(t, 4)
                    t.rollback()
                with rejected("Neo.ClientError.Transaction.TransactionTimedOut"):
                    tx.commit()
            count(s, 4)

    def scoped(self, addr, d):
        with self.case("pool-switch"):
            for auth, n in [(self.owner, 4), (self.tenant, 3), (self.owner, 4)]:
                with session(d, auth=credentials(auth)) as s:
                    count(s, n)
                    if n == 3:
                        with rejected(FORBIDDEN):
                            s.run("CREATE (:V {id:9})").consume()
        with driver(addr, self.tenant) as tenant, session(tenant) as s:
            with self.case("projection"):
                expected = [[{"_label": "V", "_id": idx, "id": key, "name": "public"}]
                            for idx, key in enumerate([1, 3, 4], 1)]
                expect(s.run("MATCH (v) RETURN v ORDER BY v.id"), ["v"], expected)
                expect(s.run("MATCH (x)-[e:E]->(y) RETURN x.id AS a,y.id AS b ORDER BY a"),
                       ["a", "b"], [[1, 3], [3, 4]])
                for q in ("MATCH (n:Hidden) RETURN n", "MATCH (n:V) RETURN n.secret"):
                    with rejected("Neo.ClientError.Statement.SemanticError"):
                        s.run(q).consume()
            with self.case("procedures"):
                check(s.run("CALL pavo.stats()").values() == [[3, 2, 2, 2]], "scoped aggregate")
                names = s.run("CALL pavo.procedures()").value("name")
                check(names == sorted(self.tenant["procedures"]), "procedure names")
                check(s.run("CALL pavo.tables()").value("name") == ["E", "V"], "catalog")
                with rejected(FORBIDDEN):
                    s.run("CALL show_tables()").consume()
            if self.analytics:
                with self.case("algorithms"):
                    ids = s.run("CALL algo.degree()").value("nodeId")
                    check(sorted(ids) == [1, 2, 3], "algorithm projection")
                with self.case("retrieval"):
                    q = "CALL rag.context($p)"
                    check(not s.run(q, p={"query": "classified"}).values(), "hidden match")
                    rows = s.run(q, p={"query": "public"}).values()
                    check(rows and "classified" not in json.dumps(rows), "hidden citation")
                with self.case("proofs"):
                    rows = s.run("CALL ontology.infer($p)",
                                 p={"transitive": ["E"], "explain": True}).data()
                    check(len(rows) == 1 and rows[0]["evidence"] == [4, 5], "wrong evidence")
                    ids = [p["edgeId"] for p in rows[0]["proof"] if "edgeId" in p]
                    check(sorted(ids) == [4, 5], "unexpected hidden proof")
            with self.case("stale-page"):
                rows = s.run("MATCH (v:V) RETURN v.id AS k ORDER BY k")
                check(next(rows)["k"] == 1, "first page")
                with session(d) as other:
                    other.run("MATCH (v:V {id:3}) SET v.team='B'").consume()
                with rejected("Neo.ClientError.Security.AuthorizationExpired"):
                    next(rows)
                with driver(addr, self.tenant) as fresh, session(fresh) as current:
                    count(current, 2)

    def exercise(self, binary, directory):
        fixture = Fixture(binary, directory, [self.owner, self.tenant, self.limited])
        with fixture.server("--create") as addr:
            with driver(addr, self.owner) as d:
                self.transactions(addr, d)
                self.scoped(addr, d)
            with self.case("revocation"):
                fixture.data.update(revision=2, users=[self.owner])
                fixture.replace()
                time.sleep(0.35)
                with driver(addr, self.tenant) as denied, rejected(UNAUTHORIZED):
                    denied.verify_connectivity()
                with driver(addr, self.owner) as owner, session(owner) as s:
                    count(s, 4)
        with self.case("reopen"), fixture.server() as addr:
            with driver(addr, self.owner) as d, session(d) as s:
                count(s, 4)
                expect(s.run("MATCH (v:V {id:3}) RETURN v.team AS team"), ["team"], [["B"]])
        for name, status in self.cases.items():
            if not self.analytics and name in OPTIONAL:
                check(status == "not-run", "unexpected optional test")
            else:
                check(status == "pass", "incomplete scenario list")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--no-analytics", action="store_true")
    args = parser.parse_args()
    logging.getLogger("neo4j").setLevel(logging.CRITICAL)
    report = dict(format=1, utc=datetime.now(timezone.utc).isoformat(), passed=False,
                  platform=platform.system(), arch=platform.machine(), python=platform.python_version(),
                  suiteSha256=fingerprint(Path(__file__)), analytics=not args.no_analytics)
    tests = Suite(report, not args.no_analytics)
    with args.report.open("x", encoding="utf-8") as output:
        try:
            report["driver"] = importlib.metadata.version("neo4j")
            check(report["driver"] == DRIVER, "expected Python driver " + DRIVER)
            server = args.server.resolve(strict=True)
            report["binarySha256"] = fingerprint(server)
            with tempfile.TemporaryDirectory(prefix="pavo-driver-") as tmp:
                tests.exercise(server, Path(tmp))
            report["passed"] = True
        except Difference as exc:
            report["difference"] = str(exc)
        except Exception as exc:
            report["reason"] = error_code(exc)
        json.dump(report, output, indent=2, allow_nan=False)
    print("PavoDB Bolt:", "PASS" if report["passed"] else "FAIL",
          sum(v == "pass" for v in tests.cases.values()), "of", len(CASES), "cases")
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
