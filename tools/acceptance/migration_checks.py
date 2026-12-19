"""通过真实候选库复验迁移失败、暂存恢复和往返结果。每项只使用独立的临时目录。"""

import os
from pathlib import Path
import shlex
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "migration"))
from bundle import Bundle, file_hash, part_path, write_bundle
from migrate import connect, export, restore


V = {"name": "V", "kind": "NODE", "columns": [["id", "INT64"], ["note", "STRING"]],
     "pk": "id", "ends": []}
S = {"name": "S", "kind": "NODE", "columns": [["code", "STRING"]], "pk": "code", "ends": []}
E = {"name": "E", "kind": "REL", "columns": [["lane", "INT64"]], "pk": None,
     "ends": [["V", "S"], ["V", "V"]]}
CREATE = "CREATE NODE TABLE V(id INT64 PRIMARY KEY,note STRING)"
SELECT = "MATCH (v:V) RETURN v.id,v.note ORDER BY v.id"
DATA = [[1, "first"], [2, None], [3, "last"]]


class Migration(unittest.TestCase):
    def setUp(self):
        self.runner = shlex.join([os.environ["PAVO_RUNNER"]])
        tmp = tempfile.TemporaryDirectory(prefix="pavo-migrate-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.source = self.root / "source"
        self.out = self.root / "bundle"
        self.work = self.root / "stage"
        self.target = self.work / "graph"

    def fixture(self, rows=DATA, schema=None, extra=None):
        streams = {("V",): rows, **(extra or {})}

        def scan(_tables, name, pair):
            return iter(streams.get((name, *(pair or [])), []))

        sha = write_bundle(self.out, {"version": "test"}, schema or [V], scan, 2)
        return Bundle(self.out, sha)

    def stage(self, bundle, rows):
        self.work.mkdir()
        (self.work / "source.sha256").write_text(bundle.sha, encoding="ascii")
        with connect(self.runner, self.target) as db:
            db.execute(CREATE)
            for key, note in rows:
                db.execute("CREATE (:V {id:$id,note:$note})", id=key, note=note)

    def rows(self, path, text=SELECT):
        with connect(self.runner, path) as db:
            return list(db.scan(text))

    def load(self, bundle, resume=False):
        return restore(self.runner, bundle, self.work, resume=resume)

    def test_constraints(self):
        with connect(self.runner, self.source) as db:
            db.execute("CREATE NODE TABLE N(id INT64 PRIMARY KEY, email STRING NOT NULL, UNIQUE(email))")
            db.execute("CREATE (:N {id:1,email:'local'})")
        before = file_hash(self.source)
        with self.assertRaisesRegex(ValueError, "cannot preserve property constraints"):
            export(self.runner, self.source, self.out, "candidate", 2)
        self.assertFalse(self.out.exists())
        self.assertEqual(file_hash(self.source), before)

    def test_dirty_snapshot(self):
        with connect(self.runner, self.source) as db:
            db.execute(CREATE)
        before = file_hash(self.source)
        sidecar = self.source.with_suffix(".wal")
        sidecar.write_bytes(b"pending")
        with self.assertRaisesRegex(ValueError, "dirty snapshot"):
            export(self.runner, self.source, self.out, "candidate", 2)
        self.assertEqual(file_hash(self.source), before)
        self.assertEqual(sidecar.read_bytes(), b"pending")
        self.assertFalse(self.out.exists())

    def test_manifest(self):
        bundle = self.fixture()
        stale = ("a" if bundle.sha[0] != "a" else "b") + bundle.sha[1:]
        with self.assertRaisesRegex(ValueError, "wrong manifest digest"):
            self.load(Bundle(self.out, stale))
        self.assertFalse(self.work.exists())

    def test_destination(self):
        bundle = self.fixture()
        self.work.mkdir()
        self.target.write_bytes(b"previous")
        with self.assertRaises(FileExistsError):
            self.load(bundle)
        self.assertEqual(list(self.work.iterdir()), [self.target])
        self.assertEqual(self.target.read_bytes(), b"previous")

    def test_identity(self):
        bundle = self.fixture()
        self.stage(bundle, DATA[:2])
        before = file_hash(self.target)
        (self.work / "source.sha256").write_text("different", encoding="ascii")
        with self.assertRaisesRegex(ValueError, "matching staging"):
            self.load(bundle, True)
        self.assertEqual(before, file_hash(self.target))

    def test_incomplete_schema(self):
        bundle = self.fixture(schema=[V, S])
        self.stage(bundle, DATA[:2])
        with self.assertRaisesRegex(ValueError, "populated incomplete schema"):
            self.load(bundle, True)
        self.assertEqual(self.rows(self.target, "CALL show_tables() RETURN *"), [[0, "V", "NODE", ""]])
        self.assertEqual(self.rows(self.target), DATA[:2])

    def test_changed_content(self):
        bundle = self.fixture()
        wrong = [[1, "updated"], [2, None]]
        self.stage(bundle, wrong)
        with self.assertRaisesRegex(ValueError, "typed multiset mismatch"):
            self.load(bundle, True)
        self.assertEqual(self.rows(self.target), wrong)

    def test_partial_shard(self):
        bundle = self.fixture()
        self.stage(bundle, DATA[:1])
        with self.assertRaisesRegex(ValueError, "partial shard"):
            self.load(bundle, True)
        self.assertEqual(self.rows(self.target), DATA[:1])

    def test_extra_rows(self):
        bundle = self.fixture()
        rows = DATA + [[4, "manual"]]
        self.stage(bundle, rows)
        with self.assertRaisesRegex(ValueError, "extra target rows"):
            self.load(bundle, True)
        self.assertEqual(self.rows(self.target), rows)

    def test_resume(self):
        bundle = self.fixture()
        self.stage(bundle, DATA[1::-1])
        self.assertEqual(self.rows(self.load(bundle, True)), DATA)
        self.assertEqual(self.rows(self.load(bundle, True)), DATA)

    def test_mixed_keys(self):
        # 同一可见值 1 分别属于整数和文本主键。空端点组也必须保留在目录内。
        bundle = self.fixture(schema=[S, V, E], extra={
            ("S",): [["1"], ["01"]],
            ("E", "V", "S"): [[1, "1", 7], [1, "01", 9]],
        })
        self.load(bundle)
        self.assertEqual(self.rows(self.target, "CALL show_connection('E') RETURN *"),
                         [["V", "S"], ["V", "V"]])
        edges = "MATCH (a:V)-[r:E]->(b:S) RETURN a.id,b.code,r.lane ORDER BY r.lane"
        self.assertEqual(self.rows(self.target, edges), [[1, "1", 7], [1, "01", 9]])
        self.assertEqual(self.rows(self.target, "MATCH (a:V)-[:E]->(b:V) RETURN a.id"), [])

    def test_duplicate_key(self):
        bundle = self.fixture([[1, "before"], [1, "duplicate"]])
        with self.assertRaisesRegex(RuntimeError, "execute/constraint"):
            self.load(bundle)
        self.assertEqual(self.rows(self.target), [])

    def test_missing_endpoint(self):
        bundle = self.fixture(schema=[S, V, E], extra={("E", "V", "S"): [[1, "missing", 3]]})
        with self.assertRaisesRegex(ValueError, "missing rows on reopen"):
            self.load(bundle)
        self.assertEqual(self.rows(self.target), DATA)
        self.assertEqual(self.rows(self.target, "MATCH (a:V)-[:E]->(b:S) RETURN a.id"), [])

    def test_text_as_value(self):
        note = "引号 '}) DELETE n\n🦚\u2028末尾"
        with connect(self.runner, self.source) as db:
            db.execute(CREATE)
            db.execute("CREATE (:V {id:1,note:$note}), (:V {id:2,note:''})", note=note)
        sha = export(self.runner, self.source, self.out, "candidate", 1)
        self.assertEqual(self.rows(self.load(Bundle(self.out, sha))), [[1, note], [2, ""]])

    def test_recheck_before_use(self):
        bundle = self.fixture()
        # 已经通过构造时的全量验证，真正使用分片前仍要再次核对。
        part_path(self.out, 0).write_bytes(b"[]\n")
        with self.assertRaisesRegex(ValueError, "damaged shard 0"):
            self.load(bundle)
        self.assertEqual(self.rows(self.target), [])


if __name__ == "__main__":
    unittest.main()
