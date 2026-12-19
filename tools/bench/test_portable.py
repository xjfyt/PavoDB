"""Guard closed fixture exchange. No prebuilt CLI or external host required."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench import Failure
import portable


class Exchange(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "合成 α.pavo"
        self.copy = self.path.with_name("新副本.pavo")
        self.path.write_bytes(b"closed")
        self.sha = portable.digest(self.path)

    def test_hash_check_precedes_open(self):
        with patch.object(portable, "invoke") as cli:
            for sha in ("", "A" * 63, "G" * 64, "0" * 64, self.sha + "\n"):
                with self.subTest(sha=sha), self.assertRaises(Failure):
                    portable.verify("pavo", self.path, sha)
            cli.assert_not_called()
        portable.assert_digest(self.path, self.sha.upper())

    def test_recheck_even_after_failing_read(self):
        def mutate(*args):
            self.path.write_bytes(b"modified")
            raise Failure("fail", "read failed")

        with patch.object(portable, "check_rows", side_effect=mutate):
            with self.assertRaisesRegex(Failure, "digest"):
                portable.verify("pavo", self.path, self.sha)

    def test_never_overwrite_or_reuse_a_target(self):
        self.copy.write_bytes(b"preserve")
        with self.assertRaises(FileExistsError):
            portable.copy_new(self.path, self.copy, self.sha)
        with patch.object(portable, "invoke") as cli:
            for target in (self.path, self.copy):
                with self.assertRaises(Failure):
                    portable.mark("pavo", self.path, self.sha, target, "label")
                with self.assertRaises(Failure):
                    portable.create("pavo", target)
            cli.assert_not_called()
        self.assertEqual(self.copy.read_bytes(), b"preserve")
        portable.assert_digest(self.path, self.sha)

    def test_links_are_not_closed_files(self):
        try:
            self.copy.symlink_to(self.path)
        except OSError as error:
            self.skipTest(str(error))
        with self.assertRaises(Failure):
            portable.assert_digest(self.copy, self.sha)

    def test_marker_only_in_new_verified_copy(self):
        marker = '本地 "①"'
        checks = []

        def verify(cli, path, sha, label=None):
            portable.assert_digest(path, sha)
            checks.append((path, label))
            return {"sha256": sha}

        def write(cli, mode, path, source, atomic, option, text, script):
            self.assertEqual(checks, [(self.path, None)])
            self.assertEqual((mode, path, source, atomic, option),
                             ("--existing", self.copy, "--script", "--atomic", "--params"))
            self.assertEqual(script, portable.MARK)
            self.assertNotIn(marker, script)
            self.assertEqual(json.loads(text)["receipt"], "已验收 / " + marker)
            self.assertEqual(path.read_bytes(), b"closed")
            path.write_bytes(b"updated")

        with patch.object(portable, "verify", side_effect=verify), \
                patch.object(portable, "invoke", side_effect=write):
            report = portable.mark("pavo", self.path, self.sha, self.copy, marker)
        self.assertEqual(checks, [(self.path, None), (self.copy, marker)])
        self.assertEqual(report, {"sourceSha256": self.sha, "sha256": portable.digest(self.copy)})
        portable.assert_digest(self.path, self.sha)

    def test_invalid_label_or_incorrect_source_prevents_copy(self):
        with patch.object(portable, "invoke") as cli:
            for marker in ("", "   ", "abc\n", "x" * 81):
                with self.subTest(marker=marker), self.assertRaises(Failure):
                    portable.mark("pavo", self.path, self.sha, self.copy, marker)
            with self.assertRaises(Failure):
                portable.mark("pavo", self.path, "0" * 64, self.copy, "label")
            cli.assert_not_called()
            self.assertFalse(self.copy.exists())

    def test_exact_types(self):
        for value in (True, 1.0, "1"):
            with self.subTest(value=value), self.assertRaises(Failure):
                portable.exact({"score": value}, {"score": 1}, "score")

    def test_record_statistics_and_direction(self):
        nodes, edges = portable.records(None)
        info = {"format": 2, "epoch": 2, "nodes": 3, "edges": 4, "highWaterMark": 7,
                "hasIndexes": True, "propertyIndexes": [
                    {"table": "V", "field": key, "nonNull": 3, "distinct": 3}
                    for key in ("title", "score")]}
        clean = [[info], [{"ok": True, "operation": "verify"}], nodes, edges]
        for index, bad in enumerate(([dict(info, propertyIndexes=[])],
                                     [{"ok": False, "operation": "verify"}],
                                     [dict(nodes[0], ready=1), *nodes[1:]],
                                     [dict(edges[0], _src=2, _dst=1), *edges[1:]])):
            results = clean.copy()
            results[index] = bad
            with self.subTest(index=index), patch.object(portable, "invoke", side_effect=results):
                with self.assertRaises(Failure):
                    portable.check_rows("pavo", self.path, None)

    def test_disk_must_match_resident_and_use_indexes(self):
        marker = "receipt"
        cases = portable.queries(marker)
        full = [{"columns": cols, "rows": rows} for _, cols, rows in cases]
        nodes, edges = portable.records(marker)
        keys = {row["_id"]: row["id"] for row in nodes}
        links = [[keys[r["_src"]], r["rank"], r["note"], keys[r["_dst"]]] for r in edges]
        full.append({"columns": ["source", "rank", "note", "target"], "rows": links})

        def query(cli, mode, path, *args, **kwargs):
            if mode == "--read-only":
                return full
            self.assertEqual(mode, "--disk-query")
            index = next(i for i, (q, _, _) in enumerate(cases) if q in args)
            if "--explain" in args:
                ops = ["PropertySeek" if index in (1, 2) else "PrimaryKeySeek"]
                if index == 8:
                    ops.extend(["AdjacencySeek"] * 2)
                if fault == "plan" and index == 1:
                    ops[0] = "NodeScan"
                if fault == "two-hop" and index == 8:
                    ops.pop()
                return [{"rows": [[op] for op in ops]}]
            if fault == "old" and index == 2:
                return [dict(full[index], rows=[[portable.ROOT]])]
            if fault == "parallel" and index == 5:
                return [dict(full[index], rows=full[index]["rows"][1:])]
            return [full[index]]

        with patch.object(portable, "invoke", side_effect=query):
            fault = None
            self.assertEqual(len(portable.check_queries("pavo", self.path, marker)), 4)
            for fault in ("plan", "two-hop", "old", "parallel"):
                with self.subTest(fault=fault), self.assertRaises(Failure):
                    portable.check_queries("pavo", self.path, marker)


if __name__ == "__main__":
    unittest.main()
