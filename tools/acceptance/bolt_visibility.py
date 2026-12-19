"""Recheck projected graph, algorithm, proof and client export on each authorization change."""

import argparse
import importlib.metadata
import json
import logging
from pathlib import Path
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/conformance"))
from bolt_candidate import (DRIVER, FORBIDDEN, UNAUTHORIZED, Fixture, Suite, check, driver,
                            rejected, seed, session)


def export(tx, path, keys, arcs, names=True):
    nodes = tx.run("MATCH (v) RETURN v ORDER BY v.id").value("v")
    edges = tx.run("MATCH (x)-[e]->(y) RETURN e ORDER BY x.id").value("e")
    path.write_text(json.dumps({"nodes": nodes, "edges": edges}, ensure_ascii=False,
                               sort_keys=True, allow_nan=False), encoding="utf-8")
    expected = [{"_id": n, "_label": "V", "id": key} for n, key in enumerate(keys, 1)]
    if names:
        for node in expected:
            node["name"] = "public"
    rels = [{"_id": n, "_label": "E", "_src": a, "_dst": b, "evidence": text}
            for n, (a, b, text) in enumerate(arcs, len(keys) + 1)]
    check(json.loads(path.read_bytes()) == {"nodes": expected, "edges": rels},
          "projected client export or physical identifiers changed")


def algorithms(tx, degrees, table_count):
    edges = sum(out for _, out in degrees)
    check(tx.run("CALL pavo.stats()").values() == [[len(degrees), edges, table_count, table_count]],
          "hidden rows affected counts")
    check(tx.run("CALL pavo.tables()").value("name") == (["E", "V"] if table_count == 2 else ["V"]),
          "hidden catalog")
    rows = tx.run("CALL algo.degree()").data()
    actual = sorted((r["nodeId"], r["inDegree"], r["outDegree"]) for r in rows)
    check(actual == [(i, a, b) for i, (a, b) in enumerate(degrees, 1)],
          "degree used an invisible node or edge")


def snapshot(addr, tenant, path, linked):
    keys = [1, 3, 4] if linked else [1, 4]
    arcs = [(1, 2, "first"), (2, 3, "last")] if linked else []
    degrees = [(0, 1), (1, 1), (1, 0)] if linked else [(0, 0), (0, 0)]
    with driver(addr, tenant) as d, session(d) as s, s.begin_transaction() as tx:
        export(tx, path, keys, arcs)
        algorithms(tx, degrees, 2)
        q = "CALL rag.context($p)"
        for word in ["classified", "withdrawn"]:
            check(not tx.run(q, p={"query": word}).values(), "private keyword match")
        rows = tx.run(q, p={"query": "public"}).data()
        check(sorted(r["nodeId"] for r in rows) == list(range(1, len(keys) + 1)),
              "retrieval kept a revoked seed")
        evidence = tx.run("CALL ontology.infer($p)",
                          p={"transitive": ["E"], "explain": True}).data()
        encoded = json.dumps([rows, evidence], allow_nan=False)
        check(all(x not in encoded for x in ["classified", "withdrawn", "secret", "team"]),
              "retrieval or proof included a hidden field")
        if linked:
            check(len(evidence) == 1, "wrong proof count")
            row = evidence[0]
            check([row["source"], row["relation"], row["target"], row["evidence"]]
                  == [1, "E", 3, [4, 5]], "wrong derived relation")
            check(sorted(item["edgeId"] for item in row["proof"] if "edgeId" in item) == [4, 5],
                  "hidden proof edge")
        else:
            check(not evidence, "fact survived loss of the intermediate entity")
        tx.commit()
    return encoded


def narrowed(addr, account, path):
    with driver(addr, account) as d, session(d) as s:
        with s.begin_transaction() as tx:
            export(tx, path, [4], [], names=False)
            algorithms(tx, [(0, 0)], 1)
            tx.commit()
        for procedure in ["rag.context", "ontology.infer", "show_tables"]:
            with rejected(FORBIDDEN):
                s.run(f"CALL {procedure}()").consume()
        for query in ["MATCH (n:V) RETURN n.name", "MATCH (:V)-[e:E]->(:V) RETURN e"]:
            with rejected("Neo.ClientError.Statement.SemanticError"):
                s.run(query).consume()


def exercise(binary, root):
    suite = Suite({}, True)
    owner, tenant = suite.owner, suite.tenant
    fixture = Fixture(binary, root, [owner, tenant])
    with fixture.server("--create") as addr:
        with driver(addr, owner) as d, session(d) as s:
            seed(s)
            a, b = root / "first.json", root / "second.json"
            initial = snapshot(addr, tenant, a, True)
            s.run("MATCH (v:V {id:2}) SET v.name='withdrawn'").consume()
            s.run("CREATE (:Hidden {id:11})").consume()
            check(initial == snapshot(addr, tenant, b, True), "hidden update changed evidence")
            check(a.read_bytes() == b.read_bytes(), "hidden update changed export")
            s.run("MATCH (v:V {id:3}) SET v.team='B'").consume()
            snapshot(addr, tenant, root / "unlinked.json", False)
        tenant["scope"] = [dict(table="V", fields=["id"], equals=[dict(field="id", value=4)])]
        tenant["procedures"] = ["pavo.stats", "pavo.tables", "algo.degree"]
        fixture.data.update(revision=2)
        fixture.replace()
        time.sleep(0.35)
        narrowed(addr, tenant, root / "restricted.json")
        fixture.data.update(revision=3, users=[owner])
        fixture.replace()
        time.sleep(0.35)
        with driver(addr, tenant) as denied, rejected(UNAUTHORIZED):
            denied.verify_connectivity()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    args = parser.parse_args()
    logging.getLogger("neo4j").setLevel(logging.CRITICAL)
    check(importlib.metadata.version("neo4j") == DRIVER, "unexpected driver version")
    with tempfile.TemporaryDirectory(prefix="pavo-visibility-") as tmp:
        exercise(args.server.resolve(strict=True), Path(tmp))
    print("Bolt visibility: client export, degree, retrieval, proof and revocation passed")
