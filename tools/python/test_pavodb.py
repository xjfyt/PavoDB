"""Integration tests require the matching local pavo-runner, no installed packages."""
import os
from pathlib import Path
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor

from graphrag import demo, ingest
from pavodb import Session, PavoError, Result


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/acceptance/fixtures"))
from fault_runner import fault_runner, locked


SUFFIX = ".exe" if os.name == "nt" else ""
RUNNER = os.environ.get("PAVO_RUNNER", ROOT / "target" / "debug" / ("pavo-runner" + SUFFIX))
DDL = "CREATE NODE TABLE Paper(id INT64, name STRING, PRIMARY KEY(id))"
INSERT = "CREATE (:Paper {id:$id,name:$name})"


class Client(unittest.TestCase):
    def setUp(self):
        self.db = Session(runner=RUNNER)
        self.addCleanup(self.db.close)

    def test_explicit_write_only_and_pinned_reads(self):
        with self.assertRaises(PavoError) as denial:
            self.db.query(DDL)
        self.assertEqual(denial.exception.stage, "transaction")
        with self.db.transaction(read_only=False):
            self.db.query(DDL)
            self.db.query(INSERT, {"id": 1, "name": "A"})
        with self.db.transaction():
            self.assertEqual(self.db.query("MATCH (p:Paper) RETURN p.name").rows, [["A"]])
            with self.assertRaises(PavoError):
                with self.db.transaction(read_only=False):
                    self.fail("nested transaction")
        with self.assertRaises(TypeError):
            with self.db.transaction(read_only="false"):
                self.fail("invalid readOnly flag")

    def test_reopen_prepared_and_foreign_handle(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sample.pavo"
            with self.assertRaises(FileNotFoundError):
                Session(path, runner=RUNNER)
            self.assertFalse(path.exists())
            title = "标题 '\n:commit\n' 🦚"
            values = {"id": (1 << 63) - 1, "name": title}
            with Session(path, runner=RUNNER, create=True) as db:
                with db.transaction(read_only=False):
                    db.query(DDL)
                    plan = db.prepare(INSERT)
                    plan.query(values)
                with self.assertRaises(TypeError):
                    self.db.query(plan, values)
            with self.assertRaises(RuntimeError):
                plan.query(values)
            with self.assertRaises(FileExistsError):
                Session(path, runner=RUNNER, create=True)
            with Session(path, runner=RUNNER) as db:
                data = db.query("MATCH (p:Paper) RETURN p.id AS id, p.name AS name")
                self.assertEqual(list(data.records()), [values])

    def test_read_only_file_unchanged(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "closed.pavo"
            with Session(path, runner=RUNNER, create=True) as db:
                with db.transaction(read_only=False):
                    db.query(DDL)
            before = path.read_bytes()
            with Session(path, runner=RUNNER, read_only=True) as db:
                self.assertEqual(db.query("MATCH (n:Paper) RETURN n").rows, [])
                with self.assertRaises(PavoError):
                    with db.transaction(read_only=False):
                        self.fail("write transaction on a read-only file")
                with self.assertRaises(PavoError):
                    db.query(INSERT, {"id": 1, "name": "denied"})
            self.assertEqual(path.read_bytes(), before)
            with self.assertRaises(ValueError):
                Session(path, runner=RUNNER, read_only=True, create=True)

    def test_graph_limit_validation_before_startup(self):
        with tempfile.TemporaryDirectory() as tmp:
            runner = Path(tmp) / "absent-runner"
            path = Path(tmp) / "absent.pavo"
            for bad in [True, False, 1.0, 1.5, "1024"]:
                with self.subTest(bad=bad), self.assertRaisesRegex(TypeError, "max_graph_bytes"):
                    Session(path, runner=runner, create=True, max_graph_bytes=bad)
            for bad in [0, -1, 2**32 + 1]:
                with self.subTest(bad=bad), self.assertRaisesRegex(ValueError, "max_graph_bytes"):
                    Session(path, runner=runner, create=True, max_graph_bytes=bad)
            with self.assertRaisesRegex(ValueError, "max_graph_bytes"):
                Session(runner=runner, max_graph_bytes=1024)
            self.assertFalse(path.exists())

    def test_graph_limit_at_open_and_commit(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "limits.pavo"
            with Session(path, runner=RUNNER, create=True, max_graph_bytes=1024) as db:
                with db.transaction(read_only=False):
                    db.query(DDL)
                    db.query(INSERT, {"id": 1, "name": "kept"})
                with self.assertRaises(PavoError) as overflow:
                    with db.transaction(read_only=False):
                        db.query(INSERT, {"id": 2, "name": "rolled back"})
                        db.query(INSERT, {"id": 3, "name": "x" * 2048})
                self.assertEqual(overflow.exception.stage, "storage")
            with Session(path, runner=RUNNER, read_only=True, max_graph_bytes=1024) as ro:
                self.assertEqual(ro.query("MATCH (p:Paper) RETURN p.id,p.name").rows, [[1, "kept"]])
            for read_only in [True, False]:
                with self.assertRaises(PavoError) as rejected:
                    Session(path, runner=RUNNER, read_only=read_only, max_graph_bytes=1)
                self.assertEqual(rejected.exception.stage, "storage")
            # Limits apply to this open only. Omitting the option restores the default.
            with Session(path, runner=RUNNER, max_graph_bytes=None) as db:
                self.assertEqual(db.query("MATCH (p:Paper) RETURN p.id,p.name").rows, [[1, "kept"]])
                with db.transaction(read_only=False):
                    db.query(INSERT, {"id": 2, "name": "x" * 2048})

    def test_user_exception_and_caught_engine_failure_rollback(self):
        with self.db.transaction(read_only=False):
            self.db.query(DDL)
        plan = self.db.prepare(INSERT)
        with self.assertRaisesRegex(ValueError, "missing source"):
            with self.db.transaction(read_only=False):
                plan.query({"id": 1, "name": None})
                raise ValueError("missing source")
        with self.assertRaises(PavoError) as failure:
            with self.db.transaction(read_only=False):
                plan.query({"id": 1, "name": "a"})
                with self.assertRaises(PavoError) as duplicate:
                    plan.query({"id": 1, "name": "b"})
                self.assertEqual(duplicate.exception.stage, "constraint")
        self.assertEqual(failure.exception.stage, "transaction")
        self.assertEqual(self.db.query("MATCH (p:Paper) RETURN p").rows, [])

    def test_pages_preserve_null_and_duplicates(self):
        statement = self.db.prepare("UNWIND $ids AS v RETURN v")
        for size in (1, 2, 4):
            data = statement.query({"ids": [2, 1, None, 1]}, page_size=size)
            self.assertEqual(data.columns, ["v"])
            self.assertEqual(data.rows, [[2], [1], [None], [1]])
            self.assertEqual(statement.query({"ids": []}, page_size=size).columns, ["v"])
        with self.assertRaises(ValueError):
            list(Result(["x", "x"], [[1, 2]]).records())

    def test_invalid_inputs_leave_session_usable(self):
        for bad in [float("nan"), 2**63, {1: "invalid"}, object()]:
            with self.assertRaises((TypeError, ValueError)):
                self.db.query("RETURN $x", {"x": bad})
        for bad in (0, -1, False):
            with self.assertRaises(ValueError):
                self.db.query("RETURN 1", page_size=bad)
        with self.assertRaises(ValueError):
            self.db.call("algo.pagerank() RETURN *; MATCH (x) DETACH DELETE x")
        with self.assertRaises(ValueError):
            self.db.query("RETURN $x", {"x": "a" * (4 * 1024 * 1024)})
        self.assertEqual(self.db.query("RETURN 1").rows, [[1]])

    def test_thread_ownership_and_close(self):
        with ThreadPoolExecutor(max_workers=1) as pool:
            with self.assertRaises(RuntimeError):
                pool.submit(self.db.query, "RETURN 1").result()
        self.assertEqual(self.db.query("RETURN 1").rows, [[1]])
        self.db.close()
        self.db.close()
        with self.assertRaises(RuntimeError):
            self.db.query("RETURN 1")

    def test_graphrag_provenance_and_rank(self):
        context = list(demo(self.db, "树冠覆盖").records())
        self.assertEqual(len(context), 3)
        self.assertEqual({e["text"] for row in context for e in row["evidence"]},
                         {"图 1", "第 6 页"})
        ranked = list(self.db.call("algo.pagerank", {"topK": 1}).records())
        self.assertEqual(len(ranked), 1)
        seed = next(r for r in context if r["hops"] == 0)
        self.assertEqual(ranked[0]["nodeId"], seed["nodeId"])

    def test_graphrag_rejects_missing_endpoints(self):
        with self.assertRaisesRegex(ValueError, "endpoints"):
            ingest(self.db, [], [], [{"doc": 2, "topic": 3, "evidence": "x"}])
        self.assertEqual(self.db.query("CALL show_tables() RETURN *").rows, [])

    def test_child_exit_invalidates_session(self):
        self.db._proc.kill()
        self.db._proc.wait(timeout=5)
        with self.assertRaises(PavoError) as error:
            self.db.query("RETURN 1")
        self.assertEqual(error.exception.stage, "transport")
        with self.assertRaises(RuntimeError):
            self.db.query("RETURN 1")

    def test_stalled_runner_is_terminated(self):
        runner = fault_runner(self, "stall")
        with self.assertRaises(PavoError) as error:
            Session(runner=runner, timeout=1.5)
        self.assertEqual(error.exception.stage, "timeout")
        self.assertEqual(runner.with_suffix(".lock").read_bytes(), b"ready")
        self.assertFalse(locked(runner))

    def test_wrong_response_id_is_rejected(self):
        runner = fault_runner(self, "malformed")
        with self.assertRaises(PavoError) as error:
            Session(runner=runner, timeout=5.0)
        self.assertEqual(error.exception.stage, "transport")
        self.assertEqual(runner.with_suffix(".seen").read_bytes(), b"open")

    def test_lost_commit_acknowledgement_retires_session(self):
        runner = fault_runner(self, "commit")
        with Session(runner=runner, timeout=5) as db:
            with self.assertRaises(PavoError) as error:
                with db.transaction(read_only=False):
                    pass
            self.assertEqual(runner.with_suffix(".seen").read_bytes(), b"commit")
            self.assertEqual(error.exception.stage, "transport")
            self.assertIn("Commit outcome unknown", str(error.exception))
            with self.assertRaisesRegex(RuntimeError, "session is closed"):
                db.query("RETURN 1")


if __name__ == "__main__":
    unittest.main()
