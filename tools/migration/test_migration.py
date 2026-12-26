"""不启动引擎的分片与断点测试。真实进程入口见 roundtrip.py。"""

from contextlib import nullcontext
import copy
from pathlib import Path
import shlex
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bundle import Bundle, catalog, check_row, part_path, write_bundle
from migrate import describe, insert, restore, runner_argv, verified_prefix


SCHEMA = [
    {"name": "V", "kind": "NODE", "columns": [["id", "INT64"], ["note", "STRING"]],
     "pk": "id", "ends": []},
    {"name": "W", "kind": "NODE", "columns": [["code", "STRING"]],
     "pk": "code", "ends": []},
    {"name": "E", "kind": "REL", "columns": [["tag", "STRING"]],
     "pk": None, "ends": [["V", "V"], ["V", "W"]]},
]

DATA = {
    ("V",): [[1, None], [2**63 - 1, "中文\n\u2028\t"]],
    ("W",): [["甲"]],
    ("E", "V", "V"): [[1, 1, None]],
    ("E", "V", "W"): [[1, "甲", "tag"], [1, "甲", "tag"]],
}


def reader(data):
    return lambda tables, name, pair: iter(data[(name, *(pair or []))])


class RunnerTests(unittest.TestCase):
    def test_windows_paths_and_quoted_arguments(self):
        command = (r'D:\tools\python.exe "C:\图 数据\reference.py" kuzu '
                   r'--dir \\host\share\fixtures #1')
        self.assertEqual(runner_argv(command, windows=True),
                         [r'D:\tools\python.exe', r'C:\图 数据\reference.py', 'kuzu',
                          '--dir', r'\\host\share\fixtures', '#1'])

    def test_single_executable_after_outer_quotes_are_stripped(self):
        with TemporaryDirectory() as directory:
            runner = Path(directory) / "图 O'Brien test.exe"
            runner.touch()
            self.assertEqual(runner_argv(str(runner), windows=True), [str(runner)])

    def test_generated_commands_still_roundtrip(self):
        argv = [r"C:\Program Files\工具\python.exe", r"D:\O'Brien\ref.py",
                'a"b', '', 'value & arg', 'C:\\']
        for windows in (True, False):
            self.assertEqual(runner_argv(shlex.join(argv), windows=windows), argv)

    def test_posix_escapes_are_preserved(self):
        self.assertEqual(runner_argv(r'./test\ runner --dir "a b"', windows=False),
                         ['./test runner', '--dir', 'a b'])

    def test_malformed_command(self):
        for windows in (True, False):
            for command in ('', '  ', '"" foo', '"unfinished'):
                with self.subTest(windows=windows, command=command), self.assertRaises(ValueError):
                    runner_argv(command, windows=windows)


class MigrationTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "export"
        self.sha = write_bundle(self.out, {"version": "test"}, SCHEMA, reader(DATA), 2)

    def test_constrained_table_cannot_be_silently_downgraded(self):
        class Source:
            def scan(self, _stmt):
                return [[0, "Protected", "NODE", "pavodb:constraints-v1"]]

        with self.assertRaisesRegex(ValueError, "cannot preserve property constraints"):
            describe(Source())

    def test_dedicated_tables_never_enter_ordinary_bundles(self):
        for name in ["PavoKnowledgeMeta", "pAvOkNoWlEdGeCoMmIt"]:
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "dedicated knowledge catalog"):
                catalog([{**SCHEMA[0], "name": name}])

        class PartialSource:
            def scan(self, _stmt):
                return [[0, "PavoKnowledgeCommit", "NODE", ""]]

        with self.assertRaisesRegex(ValueError, "dedicated knowledge catalog"):
            describe(PartialSource())

    def test_order_and_parallel_rows(self):
        bundle = Bundle(self.out, self.sha)
        self.assertEqual([s["count"] for s in bundle.shards], [2, 1, 1, 2])
        self.assertEqual(bundle.read(0), DATA[("V",)])
        self.assertEqual(bundle.read(3), DATA[("E", "V", "W")])
        self.assertEqual(bundle.shards[2]["pair"], ["V", "V"])

    def test_type_check(self):
        tables = catalog(SCHEMA)
        for key in [True, 1.0, "1", None, -(2**63) - 1, 2**63]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_row(tables, "V", None, [key, None])
        for row in [[1, 1, "tag"], [1, None, "tag"], [1, "甲"]]:
            with self.subTest(row=row), self.assertRaises(ValueError):
                check_row(tables, "E", ["V", "W"], row)

    def test_invalid_catalog(self):
        for invalid in [{"name": "X) DELETE Y"}, {"ends": [["V", "Y"]]},
                        {"columns": [["t", "DATE"]]}, {"ends": [["W", "W"]] * 2}]:
            schema = copy.deepcopy(SCHEMA)
            schema[-1].update(invalid)
            with self.assertRaises(ValueError):
                catalog(schema)

    def test_reject_stale_manifest_and_corrupt_shard(self):
        with self.assertRaisesRegex(ValueError, "manifest digest"):
            Bundle(self.out, self.sha + "0")
        bundle = Bundle(self.out, self.sha)
        part_path(self.out, 3).write_bytes(b"[]\n")
        with self.assertRaisesRegex(ValueError, "damaged shard 3"):
            Bundle(self.out, self.sha)
        with self.assertRaisesRegex(ValueError, "damaged shard 3"):
            bundle.read(3)

    def test_refuse_existing_destination(self):
        bundle = Bundle(self.out, self.sha)
        directory = self.root / "already"
        directory.mkdir()
        guard = directory / "graph"
        guard.write_bytes(b"previous")
        with self.assertRaises(FileExistsError):
            restore("unused", bundle, directory)
        (directory / "source.sha256").write_text("wrong")
        with self.assertRaisesRegex(ValueError, "matching staging"):
            restore("unused", bundle, directory, resume=True)
        self.assertEqual(guard.read_bytes(), b"previous")

    def test_resume_requires_exact_typed_prefix(self):
        bundle = Bundle(self.out, self.sha)
        data = copy.deepcopy(DATA)
        last = data[("E", "V", "W")]
        data[("V",)].reverse()
        with patch("migrate.describe", return_value=SCHEMA), patch(
            "migrate.scan_table", side_effect=lambda db, *args: reader(data)(*args)
        ):
            self.assertEqual(verified_prefix(None, bundle), 4)
            last[0][2] = "wrong"
            with self.assertRaisesRegex(ValueError, "multiset"):
                verified_prefix(None, bundle)
            last.pop()
            with self.assertRaisesRegex(ValueError, "partial shard"):
                verified_prefix(None, bundle)
            last.clear()
            self.assertEqual(verified_prefix(None, bundle), 3)

    def test_resume_after_commit_ack_lost(self):
        bundle = Bundle(self.out, self.sha)
        directory = self.root / "interrupted"
        written = {key: [] for key in DATA}
        commits = []

        class Sink:
            def call(self, op):
                if op == "commit":
                    commits.append(op)
                    if len(commits) == 3:
                        raise RuntimeError("ack lost")

        def put(db, tables, name, pair, row):
            written[(name, *(pair or []))].append(row)

        with patch("migrate.connect", side_effect=lambda *_: nullcontext(Sink())), patch(
            "migrate.describe", return_value=SCHEMA
        ), patch(
            "migrate.scan_table", side_effect=lambda db, *args: reader(written)(*args)
        ), patch("migrate.insert", side_effect=put):
            with self.assertRaisesRegex(RuntimeError, "ack lost"):
                restore("unused", bundle, directory)
            restore("unused", bundle, directory, resume=True)
            self.assertEqual(len(commits), 4)
            self.assertEqual(written, DATA)

    def test_values_are_params(self):
        with patch("migrate.Session") as db:
            text = "'}) DELETE n"
            insert(db, catalog(SCHEMA), "V", None, [1, text])
            self.assertNotIn(text, db.execute.call_args.args[0])
            self.assertEqual(db.execute.call_args.kwargs, {"p0": 1, "p1": text})


if __name__ == "__main__":
    unittest.main()
