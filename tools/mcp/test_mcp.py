"""Exercise stdio transport with an isolated copy and the real PavoDB runner."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/python"))
from pavodb import Session

RUNNER = Path(os.environ.get("PAVO_RUNNER", ROOT / "target/debug/pavo-runner")).absolute()
SERVER = ROOT / "tools/mcp/server.py"


class Stdio(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        cls.graph = Path(directory.name).absolute() / "demo.pavo"
        with Session(cls.graph, runner=RUNNER, create=True) as db:
            with db.transaction(read_only=False):
                script = (ROOT / "examples/knowledge.cypher").read_text(encoding="utf-8")
                for stmt in script.splitlines():
                    if stmt.strip() and not stmt.startswith(":"):
                        db.query(stmt)
        cls.original = cls.graph.read_bytes()

    def connect(self, runner=RUNNER, version="2025-11-25"):
        self.proc = subprocess.Popen(
            [sys.executable, "-I", str(SERVER), "--database", str(self.graph),
             "--runner", str(runner)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE)
        self.addCleanup(self.shutdown)
        self.timer = threading.Timer(30, self.proc.kill)
        self.timer.start()
        self.seq = 0
        self.assertEqual(self.request("tools/list")["error"]["code"], -32600)
        init = self.request("initialize", {"protocolVersion": version, "capabilities": {},
                                           "clientInfo": {"name": "test", "version": "1"}})
        self.send({"method": "notifications/initialized"})
        return init["result"]

    def shutdown(self):
        try:
            self.proc.stdin.close()
            self.assertEqual(self.proc.wait(timeout=5), 0)
            self.assertEqual(self.proc.stderr.read(), b"")
            self.assertEqual(self.proc.stdout.read(), b"")
            self.assertEqual(self.graph.read_bytes(), self.original)
        finally:
            self.timer.cancel()
            self.timer.join()
            if self.proc.poll() is None:
                self.proc.kill()
                self.proc.wait()
            self.proc.stdout.close()
            self.proc.stderr.close()

    def send(self, message):
        raw = json.dumps(dict(message, jsonrpc="2.0"), ensure_ascii=False).encode()
        self.proc.stdin.write(raw + b"\n")
        self.proc.stdin.flush()

    def request(self, method, params=None):
        self.seq += 1
        self.send({"id": self.seq, "method": method, "params": params or {}})
        reply = json.loads(self.proc.stdout.readline())
        self.assertEqual((reply["id"], reply["jsonrpc"]), (self.seq, "2.0"))
        return reply

    def call(self, name, error=False, **args):
        reply = self.request("tools/call", {"name": name, "arguments": args})
        result = reply["result"]
        self.assertIs(result["isError"], error, result)
        text = result["content"][0]["text"]
        if error:
            self.assertNotIn("structuredContent", result)
            return text
        self.assertEqual(json.loads(text), result["structuredContent"])
        return result["structuredContent"]

    def test_handshake_and_catalog(self):
        init = self.connect(version="unknown")
        self.assertEqual(init["protocolVersion"], "2025-11-25")
        self.assertIn("tools", init["capabilities"])
        tools = self.request("tools/list")["result"]["tools"]
        self.assertEqual({t["name"] for t in tools}, {
            "pavo_query", "pavo_analyze", "pavo_catalog", "pavo_evidence", "pavo_ontology"})
        self.assertTrue(all(t["annotations"]["readOnlyHint"] for t in tools))
        self.assertEqual(self.call("pavo_catalog", view="stats")["rows"][0][:2], [6, 7])
        columns = self.call("pavo_catalog", view="columns", table="Paper")
        self.assertEqual(len(columns["rows"]), 2)
        self.assertIn(["rag.context", True],
                      self.call("pavo_catalog", view="procedures", limit=500)["rows"])

    def test_query_limits_and_read_only_file(self):
        self.assertEqual(self.connect(version="2025-06-18")["protocolVersion"], "2025-06-18")
        text = "汉字 🦚\n' MATCH (n) DELETE n $params"
        data = self.call("pavo_query", query="RETURN $txt AS text", params={"txt": text})
        self.assertEqual(data["rows"], [[text]])
        self.assertFalse(data["truncated"])
        small = self.call("pavo_query", query="MATCH (p:Paper) RETURN p.id ORDER BY p.id", limit=1)
        self.assertEqual(small["rows"], [[1]])
        self.assertTrue(small["truncated"])
        for stmt in ["CREATE (:Paper {id:91})", "MATCH (p:Paper) SET p.name='x'",
                     "MATCH (p:Paper) DETACH DELETE p", "CREATE NODE TABLE T(id INT64 PRIMARY KEY)"]:
            self.assertIn("[transaction]", self.call("pavo_query", error=True, query=stmt))
        self.assertEqual(self.call("pavo_query", query="MATCH (p:Paper) RETURN count(p)")["rows"],
                         [[3]])

    def test_knowledge_tools(self):
        self.connect()
        scores = self.call("pavo_analyze", procedure="algo.pagerank", options={"topK": 2})
        self.assertEqual(len(scores["rows"]), 2)
        data = self.call("pavo_evidence", options={
            "query": "树冠覆盖", "seedLabels": ["Topic"], "edgeLabels": ["Mentions"],
            "topK": 1, "hops": 1, "directed": False})
        col = data["columns"].index("evidence")
        self.assertEqual({e["text"] for row in data["rows"] for e in row[col]},
                         {"图 1", "第 6 页"})
        inferred = self.call("pavo_ontology", procedure="ontology.infer",
                             options={"transitive": ["Cites"]})
        self.assertEqual(len(inferred["rows"]), 1)

    def test_protocol_errors_and_recovery(self):
        self.connect()
        for line in (b"[]", b"NaN", b'{"id":1,"id":2}', b"x" * 300000):
            self.proc.stdin.write(line + b"\n")
            self.proc.stdin.flush()
            self.assertIn("error", json.loads(self.proc.stdout.readline()))
        self.assertEqual(self.request("unknown")["error"]["code"], -32601)
        self.assertEqual(self.request("tools/call", {"name": "bad"})["error"]["code"], -32602)
        for args in [{"limit": False}, {"limit": 501}, {"database": "x"}, {"runner": "x"}]:
            self.assertIn("[input]", self.call("pavo_catalog", error=True, **args))
        self.call("pavo_analyze", error=True, procedure="ontology.infer")
        self.call("pavo_ontology", error=True, procedure="ontology.types() RETURN *")
        failure = self.call("pavo_query", query="RETURN $a", params={"a": "x" * 70000}, error=True)
        self.assertIn("[budget]", failure)
        self.assertEqual(self.request("ping")["result"], {})

    @unittest.skipUnless(os.name == "posix", "test shim needs a POSIX executable")
    def test_cancellation_kills_stalled_runner_without_late_result(self):
        # Use an inert blocking runner here only, to make cancellation deterministic.
        marker = self.graph.with_name("waiting")
        runner = self.graph.with_name("stall")
        runner.write_text("#!/usr/bin/env python3\nimport os, time, pathlib\n"
                          f"pathlib.Path({str(marker)!r}).write_text(str(os.getpid()))\n"
                          "time.sleep(20)\n", encoding="utf-8")
        runner.chmod(0o700)
        self.connect(runner)
        self.send({"id": "slow", "method": "tools/call", "params": {"name": "pavo_catalog"}})
        deadline = time.monotonic() + 5
        while not marker.exists() or not marker.stat().st_size:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)
        self.assertIn("[busy]", self.call("pavo_catalog", error=True))
        self.send({"method": "notifications/cancelled", "params": {"requestId": "slow"}})
        while True:
            try:
                os.kill(int(marker.read_text()), 0)
            except ProcessLookupError:
                break
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)
        self.assertEqual(self.request("ping")["result"], {})


if __name__ == "__main__":
    unittest.main()
