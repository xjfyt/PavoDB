"""Real JSONL runner + live HTTP on an ephemeral loopback port."""
import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import tempfile
from threading import Thread
import unittest

from viewer import Snapshot, encode, exchange, serve


def fixture():
    # Original fixture with a self-loop, parallel edges and a reversed edge.
    queries = [
        "CREATE NODE TABLE Person(id INT64, name STRING, PRIMARY KEY(id))",
        "CREATE NODE TABLE Topic(id INT64, name STRING, PRIMARY KEY(id))",
        "CREATE REL TABLE Knows(FROM Person TO Person)",
        "CREATE REL TABLE Studies(FROM Person TO Topic)",
    ]
    for i in range(1, 10):
        label = "Person" if i <= 4 else "Topic"
        queries.append(f"CREATE (:{label} {{id:{i}, name:'样本{i}'}})")
    for i, j in ((1, 2), (1, 2), (2, 1), (2, 2), (3, 4), (4, 3),
                 (1, 5), (2, 5), (2, 6), (3, 7), (4, 8), (3, 9)):
        label, rel = ("Person", "Knows") if j <= 4 else ("Topic", "Studies")
        queries.append(f"MATCH (a:Person),(b:{label}) WHERE a.id={i} AND b.id={j} "
                       f"CREATE (a)-[:{rel}]->(b)")
    return [dict(op="execute", query=q) for q in queries]


@contextmanager
def listening(snapshot):
    with serve(snapshot) as server:
        worker = Thread(target=server.serve_forever, args=(.02,))
        worker.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            worker.join()


class Viewer(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory) / "viewer.pavo"
            exchange(cls.runner, file, fixture())
            cls.snapshot = Snapshot(cls.runner, file)

    def call(self, path, body=None, expected=200, **headers):
        with HTTPClient(self.port) as client:
            client.request("GET" if body is None else "POST", path,
                           body=encode(body) if body is not None else None,
                           headers={"Content-Type": "application/json", **headers})
            response = client.getresponse()
            content = response.read()
            self.assertEqual(response.status, expected, content[:512])
            self.assertEqual(response.getheader("Cache-Control"), "no-store")
            if response.getheader("Content-Type").startswith("application/json"):
                return json.loads(content)
            return content

    def browse(self, template, **args):
        return self.call("/api/execute_cypher", {"request": dict(template=template, **args)})

    def test_C36(self):
        with listening(self.snapshot) as self.port:
            self.assertEqual(self.call("/api/config")["engine"], "pavodb")
            self.assertTrue(self.call("/api/connect_db", {})["read_only"])
            stats = self.call("/api/get_schema_stats", {})
            self.assertEqual((stats["total_nodes"], stats["total_edges"]), (9, 12))
            self.assertEqual(len(self.browse("nodes", label="Person")["nodes"]), 4)
            self.assertIn(b"canvas", self.call("/"))
            self.assertIn(b"execute_cypher", self.call("/graph.js"))

    def test_C37(self):
        with listening(self.snapshot) as self.port:
            node, = self.browse("search", text="样本2")["nodes"]
            result = self.browse("neighbors", ids=[node["id"]])
            self.assertEqual(result["columns"], ["a", "r", "b"])
            self.assertEqual(len(result["nodes"]), 4)
            self.assertEqual(len(result["rows"]), 6)
            self.assertEqual(len({e["id"] for e in result["edges"]}), 6)
            for a, r, b in result["rows"]:
                self.assertEqual((a["id"], b["id"]), (r["source"], r["target"]))

    def test_C38(self):
        with listening(self.snapshot) as self.port:
            result = self.browse("stats")
            self.assertEqual(result["columns"], ["label", "count"])
            self.assertEqual(sorted(result["rows"]), [["Person", 4], ["Topic", 5]])
            self.assertEqual(result["nodes"] + result["edges"], [])

    def test_C39(self):
        with listening(self.snapshot) as self.port:
            for attempt in ({"query": "CREATE (:Person {id:42})"},
                            {"template": "nodes", "query": "DELETE n"},
                            {"template": "write"}):
                self.call("/api/execute_cypher", {"request": attempt}, 403)
            self.call("/api/connect_db", {"path": "other.pavo"}, 403)
            self.call("/api/config", expected=403, Origin="https://example.org")
            self.call("/api/config", expected=403, Host="example.org")
            self.assertEqual(len(self.browse("nodes")["nodes"]), 9)

    def test_C40(self):
        with listening(None) as self.port:
            self.assertEqual(self.call("/health"), {"ok": True})
            for path in ("/", "/graph.js", "/graph.css", "/api/config"):
                self.call(path, expected=404)
            self.call("/api/execute_cypher", {"request": {"template": "stats"}}, 404)


@contextmanager
def HTTPClient(port):
    conn = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        yield conn
    finally:
        conn.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--runner", required=True)
    parser.add_argument("cases", nargs="*")
    opts = parser.parse_args()
    Viewer.runner = opts.runner
    tests = unittest.TestSuite(Viewer("test_" + code) for code in
                               (opts.cases or [f"C{i}" for i in range(36, 41)]))
    raise SystemExit(0 if unittest.TextTestRunner(verbosity=2).run(tests).wasSuccessful() else 1)
